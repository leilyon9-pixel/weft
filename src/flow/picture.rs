//! Pictures handed from step to step, told apart from text by what they hold
//! and kept byte for byte.

use anyhow::{Context, Result, ensure};
use image::{ImageFormat, ImageReader};
use std::{
    fs,
    io::{BufRead, Cursor, Seek},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct Picture {
    pub mime: &'static str,
    pub extension: &'static str,
}

/// A PNG, JPEG or WebP whose size can be read, which only the header is read
/// for.
fn recognise(source: impl BufRead + Seek) -> Option<Picture> {
    let reader = ImageReader::new(source).with_guessed_format().ok()?;
    let (mime, extension) = match reader.format()? {
        ImageFormat::Png => ("image/png", "png"),
        ImageFormat::Jpeg => ("image/jpeg", "jpg"),
        ImageFormat::WebP => ("image/webp", "webp"),
        _ => return None,
    };
    reader.into_dimensions().ok()?;
    Some(Picture { mime, extension })
}

pub fn picture(content: &[u8]) -> Option<Picture> {
    recognise(Cursor::new(content))
}

/// `None` also for a file that cannot be read.
pub fn picture_at(path: &Path) -> Option<Picture> {
    recognise(std::io::BufReader::new(fs::File::open(path).ok()?))
}

/// The content of a file that has to be a picture, or why it is none.
fn read(path: &Path) -> Result<(Vec<u8>, Picture)> {
    ensure!(path.is_file(), "图片文件不存在：{}", path.display());
    let content = fs::read(path).with_context(|| format!("无法读取图片 {}", path.display()))?;
    let found = picture(&content)
        .with_context(|| format!("不是 PNG、JPEG 或 WebP 图片：{}", path.display()))?;
    Ok((content, found))
}

/// Copies the picture an agent named, relative to `base`, into `dir` as `name`.
pub(super) fn deliver(base: &Path, given: &str, dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(!given.trim().is_empty(), "没有填图片路径");
    let (content, found) = read(&base.join(given.trim()))?;
    let file = dir.join(format!("{name}.{}", found.extension));
    fs::write(&file, content)?;
    Ok(file)
}

/// Checks what a command wrote and gives it the extension of what it holds.
pub(super) fn keep(written: &Path) -> Result<PathBuf> {
    let (_, found) = read(written)?;
    let file = written.with_extension(found.extension);
    if file != written {
        fs::rename(written, &file)?;
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample(format: ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 3, image::Rgb([200, 30, 30]))
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn pictures_are_known_by_content_and_refusals_say_why() -> Result<()> {
        let temp = tempfile::tempdir()?;
        for (format, mime) in [
            (ImageFormat::Png, "image/png"),
            (ImageFormat::Jpeg, "image/jpeg"),
            (ImageFormat::WebP, "image/webp"),
        ] {
            assert_eq!(picture(&sample(format)).map(|p| p.mime), Some(mime));
        }
        assert!(picture(b"RIFF text").is_none());
        assert!(picture(&sample(ImageFormat::Png)[..12]).is_none());

        let written = temp.path().join("shot.png");
        fs::write(&written, sample(ImageFormat::Jpeg))?;
        let kept = keep(&written)?;
        assert_eq!(kept, temp.path().join("shot.jpg"));
        assert_eq!(fs::read(&kept)?, sample(ImageFormat::Jpeg));

        let refused = |given: &str| {
            deliver(temp.path(), given, temp.path(), "copy").unwrap_err().to_string()
        };
        assert!(refused(" ").contains("没有填图片路径"));
        assert!(refused("none.png").contains("图片文件不存在"));
        fs::write(temp.path().join("note.png"), "text")?;
        assert!(refused("note.png").contains("不是 PNG、JPEG 或 WebP"));
        let copy = deliver(temp.path(), "shot.jpg", temp.path(), "copy")?;
        assert_eq!(copy, temp.path().join("copy.jpg"));
        Ok(())
    }
}
