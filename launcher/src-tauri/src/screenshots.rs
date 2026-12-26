//! The pictures made with Tequila's own key, by either version. Nothing else of the player's pictures is ever looked at:
//! they are told by their names, in the folders Tequila writes to.

use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use crate::{saves, settings::Values};

pub struct Picture {
    pub path: PathBuf,
    /// When it was made, in seconds since 1970.
    pub time: u64,
}

/// `Tequila_2026-12-26_17-36-52.png` of the native version, `2026-12-26_17-36-52-287.png` of the classic one.
fn is_ours(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else { return false };
    let (stem, native) = stem.strip_prefix("Tequila_").map_or((stem, false), |stem| (stem, true));
    let fits = |text: &str, form: &str| {
        text.len() == form.len() && text.bytes().zip(form.bytes()).all(|(have, want)| if want == b'0' { have.is_ascii_digit() } else { have == want })
    };
    const TIME: &str = "0000-00-00_00-00-00";
    match stem.get(..TIME.len()) {
        Some(time) if fits(time, TIME) => {
            let rest = &stem[TIME.len()..];
            match native {
                true => rest.is_empty() || (rest.starts_with('_') && rest[1..].parse::<u32>().is_ok()),
                false => fits(rest, "-000") || rest.is_empty(),
            }
        }
        _ => false,
    }
}

/// Where the versions write them: the setting or the variable says it for the native one.
fn folders(data: &Path, values: &Values, profile: Option<&Path>, chosen: Option<&str>) -> Vec<PathBuf> {
    let mut found = vec![data.join(saves::TITLE).join("screenshots")];
    if let Some(profile) = profile {
        found.push(profile.join("Pictures").join("Tequila"));
        found.push(profile.join("Videos").join("Captures"));
        found.push(profile.join("Pictures").join("Grand Theft Auto VI"));
    }
    for set in [chosen, values.get("screenshot_folder").map(String::as_str)].into_iter().flatten() {
        let folder = PathBuf::from(set.trim());
        if folder.is_absolute() {
            found.push(folder);
        }
    }
    found
}

/// The pictures there are, the newest first.
pub fn list(data: &Path, values: &Values) -> Vec<Picture> {
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let chosen = std::env::var("LARP_SCREENSHOT_DIR").ok();
    list_in(&folders(data, values, profile.as_deref(), chosen.as_deref()))
}

fn list_in(folders: &[PathBuf]) -> Vec<Picture> {
    let mut found: Vec<Picture> = folders
        .iter()
        .flat_map(|folder| fs::read_dir(folder).into_iter().flatten().flatten())
        .filter(|entry| entry.file_name().to_str().is_some_and(is_ours))
        .filter_map(|entry| {
            let about = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            Some(Picture { path: entry.path(), time: about.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() })
        })
        .collect();
    found.sort_by(|a, b| (b.time, &b.path).cmp(&(a.time, &a.path)));
    found.dedup_by(|a, b| a.path == b.path);
    found
}

/// The picture as a JPEG of the same size: a PNG of the game is up to 20 MB, more than most chats take. Only the
/// pixels go over, nothing a file may have beside them.
#[cfg(windows)]
pub fn jpeg(path: &Path) -> anyhow::Result<Vec<u8>> {
    use anyhow::Context;
    use windows::{
        Win32::{
            Foundation::GENERIC_READ,
            Graphics::Imaging::{
                CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, IWICImagingFactory, WICBitmapDitherTypeNone,
                WICBitmapEncoderNoCache, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
            },
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STREAM_SEEK_SET,
                StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream},
            },
        },
        core::HSTRING,
    };
    // SAFETY: the plain use of Windows' own picture codecs; each object lets itself go.
    unsafe {
        // (This thread may have been set up already, in either way: both do.)
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&frame, &GUID_WICPixelFormat24bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut target, mut options) = (None, None);
        encoder.CreateNewFrame(&mut target, &mut options)?;
        let target = target.context("A frame to write to")?;
        target.Initialize(options.as_ref())?;
        let (mut width, mut height) = (0, 0);
        converter.GetSize(&mut width, &mut height)?;
        target.SetSize(width, height)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        target.SetPixelFormat(&mut format)?;
        target.WriteSource(&converter, std::ptr::null())?;
        target.Commit()?;
        encoder.Commit()?;
        let mut size = 0;
        stream.Seek(0, windows::Win32::System::Com::STREAM_SEEK_END, Some(&mut size))?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let _ = GetHGlobalFromStream(&stream);
        let mut bytes = vec![0u8; size as usize];
        let mut read = 0;
        stream.Read(bytes.as_mut_ptr().cast(), size as u32, Some(&mut read)).ok()?;
        bytes.truncate(read as usize);
        Ok(bytes)
    }
}

#[cfg(not(windows))]
pub fn jpeg(_path: &Path) -> anyhow::Result<Vec<u8>> {
    anyhow::bail!("Only on Windows")
}

/// The smallest picture there is: one white pixel.
#[cfg(test)]
pub const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0,
    0, 0, 13, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0xF8, 0xFF, 0xFF, 0xFF, 0x7F, 0, 9, 0xFB, 3, 0xFD, 5, 0x43, 0x45, 0xCA, 0, 0, 0, 0, b'I', b'E',
    b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pictures_of_tequilas_own_key_are_found() {
        for ours in ["Tequila_2026-12-26_17-36-52.png", "Tequila_2026-12-26_17-36-52_2.png", "2026-12-26_17-36-52-287.png"] {
            assert!(is_ours(ours), "{ours}");
        }
        for not in ["Screenshot 2026-12-26 173652.png", "passport.png", "Tequila_me.png", "2026-12-26_17-36-52-287.jpg", "2026-12-26.png", "Tequila_2026-12-26_17-36-52_x.png"] {
            assert!(!is_ours(not), "{not}");
        }
        let temp = tempfile::tempdir().unwrap();
        for name in ["Tequila_2026-12-26_17-36-52.png", "holiday.png"] {
            fs::write(temp.path().join(name), PNG).unwrap();
        }
        let found = list_in(&[temp.path().into(), temp.path().join("none"), temp.path().into()]);
        assert_eq!(found.len(), 1);
        let values = Values::from([("screenshot_folder".to_owned(), temp.path().display().to_string())]);
        assert!(folders(Path::new("d"), &values, None, None).contains(&temp.path().to_owned()));
        assert_eq!(folders(Path::new("d"), &Values::from([("screenshot_folder".to_owned(), "pictures".to_owned())]), None, None).len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_picture_becomes_a_jpeg() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a.png");
        fs::write(&path, PNG).unwrap();
        let bytes = jpeg(&path).unwrap();
        assert!(bytes.starts_with(&[0xFF, 0xD8, 0xFF]) && bytes.ends_with(&[0xFF, 0xD9]), "{} bytes", bytes.len());
        fs::write(&path, b"no picture").unwrap();
        assert!(jpeg(&path).is_err());
    }
}
