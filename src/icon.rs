use image::RgbaImage;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::ptr::null_mut;
use windows_sys::Win32::{
    System::LibraryLoader::{FindResourceW, LoadResource, LockResource, SizeofResource},
    UI::WindowsAndMessaging::{
        LR_DEFAULTCOLOR, LookupIconIdFromDirectoryEx, RT_GROUP_ICON, RT_ICON,
    },
};

// Resources in the main executable stay mapped for the lifetime of the process.
fn resource(kind: *const u16, id: u16) -> Option<&'static [u8]> {
    unsafe {
        let info = FindResourceW(null_mut(), id as _, kind);
        if info.is_null() {
            return None;
        }
        let size = SizeofResource(null_mut(), info) as usize;
        let loaded = LoadResource(null_mut(), info);
        if loaded.is_null() || size == 0 {
            return None;
        }
        let bytes = LockResource(loaded).cast::<u8>();
        if bytes.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(bytes, size))
    }
}

fn frame(size: u32) -> Option<&'static [u8]> {
    let group = resource(RT_GROUP_ICON, 1)?;
    // winresource embeds the ICO as one group and one RT_ICON per PNG.
    let id = unsafe {
        LookupIconIdFromDirectoryEx(group.as_ptr(), 1, size as i32, size as i32, LR_DEFAULTCOLOR)
    };
    if id <= 0 {
        return None;
    }
    resource(RT_ICON, id as u16)
}

pub fn pixels(size: u32) -> Option<RgbaImage> {
    let frame = image::load_from_memory_with_format(frame(size)?, image::ImageFormat::Png).ok()?;
    if frame.width() == size && frame.height() == size {
        Some(frame.into_rgba8())
    } else {
        Some(
            frame
                .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
                .into_rgba8(),
        )
    }
}

pub fn window_icon() -> Image {
    let Some(rgba) = pixels(128) else {
        return Image::default();
    };
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_icon_group_preserves_every_source_frame() {
        let ico = include_bytes!("../assets/white-fox-note.ico");
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        assert_eq!(count, 7);
        for entry in ico[6..6 + count * 16].chunks_exact(16) {
            let size = if entry[0] == 0 {
                256
            } else {
                u32::from(entry[0])
            };
            let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            assert!(
                frame(size).is_some_and(|data| data == &ico[offset..offset + length]),
                "missing {size}px frame"
            );
            assert_eq!(pixels(size).unwrap().dimensions(), (size, size));
        }
        assert_eq!(pixels(20).unwrap().dimensions(), (20, 20));
        assert_eq!(window_icon().size().width, 128);
    }
}
