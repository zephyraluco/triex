//! Background watchers for automatic application list synchronization:
//! - `spawn_directory_watcher`: monitors Start Menu, custom scan dirs, and plugins via `notify`.
//! - `spawn_uwp_package_watcher`: monitors Windows UWP / MSIX package completions via WinRT `PackageCatalog`.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};

/// Watches Start Menu, custom application directories, and plugins, firing `on_change`
/// with debouncing when files are added, updated, or removed.
pub fn spawn_directory_watcher<F>(dirs: Vec<PathBuf>, on_change: F) -> Option<RecommendedWatcher>
where
    F: Fn() + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            let _ = tx.send(res);
        },
        Config::default(),
    )
    .ok()?;

    let mut watched_any = false;
    for dir in dirs {
        if dir.is_dir() && watcher.watch(&dir, RecursiveMode::Recursive).is_ok() {
            watched_any = true;
        }
    }

    if !watched_any {
        return None;
    }

    std::thread::Builder::new()
        .name("triex-dir-watcher".to_string())
        .spawn(move || {
            let debounce = Duration::from_secs(2);
            let mut pending_since: Option<Instant> = None;

            loop {
                match rx.recv_timeout(Duration::from_millis(400)) {
                    Ok(Ok(_event)) => {
                        pending_since = Some(Instant::now());
                    }
                    Ok(Err(err)) => {
                        tracing::debug!("Directory watcher error: {err}");
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(since) = pending_since
                            && since.elapsed() >= debounce
                        {
                            pending_since = None;
                            on_change();
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    Some(watcher)
}

#[cfg(windows)]
mod uwp_imp {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use windows::ApplicationModel::{
        PackageCatalog, PackageInstallingEventArgs, PackageUninstallingEventArgs,
        PackageUpdatingEventArgs,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    enum WatcherMsg {
        PackageChanged,
        Shutdown,
    }

    /// Background handle that keeps the WinRT `PackageCatalog` subscription alive.
    /// Dropping this guard cleanly unregisters all event handlers and stops the monitor thread.
    pub struct UwpPackageWatcher {
        tx: mpsc::Sender<WatcherMsg>,
    }

    impl Drop for UwpPackageWatcher {
        fn drop(&mut self) {
            let _ = self.tx.send(WatcherMsg::Shutdown);
        }
    }

    pub fn spawn_uwp_package_watcher<F>(on_change: F) -> Option<UwpPackageWatcher>
    where
        F: Fn() + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<WatcherMsg>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let event_tx = tx.clone();

        let spawn_result = std::thread::Builder::new()
            .name("triex-uwp-watcher".to_string())
            .spawn(move || {
                let ro_initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();

                let setup = (|| -> windows::core::Result<_> {
                    let catalog = PackageCatalog::OpenForCurrentUser()?;

                    let install_tx = event_tx.clone();
                    let install_token = catalog.PackageInstalling(&TypedEventHandler::<
                        PackageCatalog,
                        PackageInstallingEventArgs,
                    >::new(
                        move |_sender, args| {
                            if let Some(args) = args.as_ref()
                                && args.IsComplete().unwrap_or(false)
                            {
                                let _ = install_tx.send(WatcherMsg::PackageChanged);
                            }
                            Ok(())
                        },
                    ))?;

                    let update_tx = event_tx.clone();
                    let update_token = catalog.PackageUpdating(&TypedEventHandler::<
                        PackageCatalog,
                        PackageUpdatingEventArgs,
                    >::new(
                        move |_sender, args| {
                            if let Some(args) = args.as_ref()
                                && args.IsComplete().unwrap_or(false)
                            {
                                let _ = update_tx.send(WatcherMsg::PackageChanged);
                            }
                            Ok(())
                        },
                    ))?;

                    let uninstall_tx = event_tx;
                    let uninstall_token = catalog.PackageUninstalling(&TypedEventHandler::<
                        PackageCatalog,
                        PackageUninstallingEventArgs,
                    >::new(
                        move |_sender, args| {
                            if let Some(args) = args.as_ref()
                                && args.IsComplete().unwrap_or(false)
                            {
                                let _ = uninstall_tx.send(WatcherMsg::PackageChanged);
                            }
                            Ok(())
                        },
                    ))?;

                    Ok((catalog, install_token, update_token, uninstall_token))
                })();

                let (catalog, install_token, update_token, uninstall_token) = match setup {
                    Ok(handles) => {
                        let _ = ready_tx.send(Ok(()));
                        handles
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.to_string()));
                        if ro_initialized {
                            unsafe { RoUninitialize() };
                        }
                        return;
                    }
                };

                let debounce = Duration::from_millis(1500);
                let mut pending_since: Option<Instant> = None;

                loop {
                    match rx.recv_timeout(Duration::from_millis(400)) {
                        Ok(WatcherMsg::PackageChanged) => {
                            pending_since = Some(Instant::now());
                        }
                        Ok(WatcherMsg::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(since) = pending_since
                                && since.elapsed() >= debounce
                            {
                                pending_since = None;
                                on_change();
                            }
                        }
                    }
                }

                let _ = catalog.RemovePackageInstalling(install_token);
                let _ = catalog.RemovePackageUpdating(update_token);
                let _ = catalog.RemovePackageUninstalling(uninstall_token);
                drop(catalog);

                if ro_initialized {
                    unsafe { RoUninitialize() };
                }
            });

        if let Err(err) = spawn_result {
            tracing::warn!("Failed to spawn UWP package watcher thread: {err}");
            return None;
        }

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {
                tracing::info!("Windows PackageCatalog UWP monitor ready");
                Some(UwpPackageWatcher { tx })
            }
            Ok(Err(err)) => {
                tracing::warn!("Failed to initialize Windows PackageCatalog monitor: {err}");
                None
            }
            Err(_) => {
                tracing::warn!("Timed out waiting for Windows PackageCatalog monitor startup");
                None
            }
        }
    }
}

#[cfg(not(windows))]
mod uwp_imp {
    pub struct UwpPackageWatcher;

    pub fn spawn_uwp_package_watcher<F>(_on_change: F) -> Option<UwpPackageWatcher>
    where
        F: Fn() + Send + 'static,
    {
        None
    }
}

pub use uwp_imp::{spawn_uwp_package_watcher, UwpPackageWatcher};
