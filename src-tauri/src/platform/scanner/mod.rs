pub mod system_cmd;
pub mod uwp;
pub mod watcher;
pub mod win32;

use std::collections::HashSet;

use crate::search::index::{ItemKind, RawSearchItem};
use crate::storage::plugin_repo::InstalledPluginRecord;

/// Performs a full scan across Win32 shortcuts, UWP apps, built-in system commands, and enabled plugins.
/// Application icons are extracted lazily on demand by the `icon://` protocol handler.
pub fn scan_all_items(
    custom_dirs: &[String],
    plugins: &[InstalledPluginRecord],
) -> Vec<RawSearchItem> {
    let mut items = Vec::new();
    let mut seen_names = HashSet::new();
    let mut seen_ids = HashSet::new();

    // 1. Win32 Start Menu & custom dir apps
    for item in win32::scan_win32_apps(custom_dirs) {
        let dedup_name = item.name.to_lowercase();
        if seen_ids.contains(&item.id) || seen_names.contains(&dedup_name) {
            continue;
        }
        seen_ids.insert(item.id.clone());
        seen_names.insert(dedup_name);
        items.push(item);
    }

    // 2. UWP / MSIX apps from shell:AppsFolder
    for item in uwp::scan_uwp_apps() {
        let dedup_name = item.name.to_lowercase();
        if seen_ids.contains(&item.id) || seen_names.contains(&dedup_name) {
            continue;
        }
        seen_ids.insert(item.id.clone());
        seen_names.insert(dedup_name);
        items.push(item);
    }

    // 3. Built-in system commands
    for item in system_cmd::builtin_system_commands() {
        if seen_ids.insert(item.id.clone()) {
            items.push(item);
        }
    }

    // 4. Installed and enabled plugins
    for plugin in plugins.iter().filter(|p| p.enabled) {
        let icon_key = plugin
            .manifest
            .logo
            .as_deref()
            .filter(|logo| !logo.trim().is_empty())
            .map(|logo| format!("plugin:{}:{}", plugin.id, logo.trim_start_matches('/')))
            .unwrap_or_default();
        for feature in &plugin.manifest.features {
            let id = format!("plugin:{}:{}", plugin.id, feature.code);
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            items.push(RawSearchItem {
                id,
                kind: ItemKind::Plugin,
                name: feature.explain.clone(),
                subtitle: format!("插件 · {}", plugin.name),
                exec_path: format!("{}:{}", plugin.id, feature.code),
                exec_args: String::new(),
                working_dir: String::new(),
                icon_key: icon_key.clone(),
                keywords: feature.cmds.clone(),
            });
        }
    }

    items
}
