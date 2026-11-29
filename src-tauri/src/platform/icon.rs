use std::collections::HashMap;
use std::sync::Arc;

/// Default capacity of the in-memory PNG icon LRU cache (~1.5 MB worst case at 64x64 PNG).
pub const DEFAULT_ICON_CACHE_CAPACITY: usize = 192;

/// Bounded in-memory LRU cache storing PNG-encoded application icons.
pub struct IconMemoryCache {
    capacity: usize,
    entries: HashMap<String, Arc<Vec<u8>>>,
    /// Ordered from least-recently-used (front) to most-recently-used (back).
    order: Vec<String>,
}

impl Default for IconMemoryCache {
    fn default() -> Self {
        Self::new(DEFAULT_ICON_CACHE_CAPACITY)
    }
}

impl IconMemoryCache {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: HashMap::with_capacity(cap),
            order: Vec::with_capacity(cap),
        }
    }

    pub fn get(&mut self, key: &str) -> Option<Arc<Vec<u8>>> {
        let value = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(value)
    }

    pub fn insert(&mut self, key: String, bytes: Arc<Vec<u8>>) {
        if self.entries.contains_key(&key) {
            self.entries.insert(key.clone(), bytes);
            self.touch(&key);
            return;
        }

        if self.entries.len() >= self.capacity
            && !self.order.is_empty()
        {
            let oldest = self.order.remove(0);
            self.entries.remove(&oldest);
        }

        self.order.push(key.clone());
        self.entries.insert(key, bytes);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            let k = self.order.remove(pos);
            self.order.push(k);
        }
    }
}

/// Extracts a 64x64 RGBA icon from any Win32 executable/shortcut or `shell:AppsFolder\<AUMID>`
/// via `IShellItemImageFactory` and encodes it directly into an in-memory PNG buffer.
#[cfg(windows)]
pub fn extract_icon_png_bytes(shell_parsing_name: &str) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
        SIIGBF_RESIZETOFIT,
    };

    let wide: Vec<u16> = std::ffi::OsStr::new(shell_parsing_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let (width, height, rgba) = unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let initialized = hr.is_ok();

        let extracted = (|| -> Option<(u32, u32, Vec<u8>)> {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;

            let size = SIZE { cx: 64, cy: 64 };
            // Try icon-only first for crisp app icons, then fall back to general shell thumbnail.
            let hbitmap: HBITMAP = factory
                .GetImage(size, SIIGBF_ICONONLY | SIIGBF_RESIZETOFIT)
                .or_else(|_| factory.GetImage(size, SIIGBF_RESIZETOFIT))
                .ok()?;

            let mut bm = BITMAP::default();
            let got = GetObjectW(
                hbitmap.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bm as *mut BITMAP).cast::<c_void>()),
            );
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
                let _ = DeleteObject(hbitmap.into());
                return None;
            }

            let width = bm.bmWidth as u32;
            let height = bm.bmHeight as u32;

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bm.bmWidth,
                    // Negative height requests top-down DIB ordering.
                    biHeight: -bm.bmHeight,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bgra = vec![0u8; (width * height * 4) as usize];
            let hdc = CreateCompatibleDC(None);
            let lines = GetDIBits(
                hdc,
                hbitmap,
                0,
                height,
                Some(bgra.as_mut_ptr().cast::<c_void>()),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = DeleteDC(hdc);
            let _ = DeleteObject(hbitmap.into());

            if lines == 0 {
                return None;
            }

            // Convert BGRA -> RGBA in place.
            for px in bgra.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }

            Some((width, height, bgra))
        })();

        if initialized {
            CoUninitialize();
        }

        extracted?
    };

    let mut png_bytes = Vec::with_capacity(4096);
    PngEncoder::new(&mut png_bytes)
        .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
        .ok()?;
    Some(png_bytes)
}

#[cfg(not(windows))]
pub fn extract_icon_png_bytes(_shell_parsing_name: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_cache_should_evict_least_recently_used_entry() {
        let mut cache = IconMemoryCache::new(2);
        cache.insert("a".into(), Arc::new(vec![1]));
        cache.insert("b".into(), Arc::new(vec![2]));
        // Touch "a" so "b" becomes the least recently used entry.
        assert_eq!(cache.get("a").as_deref(), Some(&vec![1]));

        cache.insert("c".into(), Arc::new(vec![3]));
        assert!(cache.get("b").is_none());
        assert_eq!(cache.get("a").as_deref(), Some(&vec![1]));
        assert_eq!(cache.get("c").as_deref(), Some(&vec![3]));
    }
}
