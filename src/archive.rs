//! Unpacking and packing archives: zip, tar, tar.gz / tgz for extraction,
//! zip for compression. Entries that try to escape the destination folder
//! (`../` tricks, absolute paths) are refused.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
}

/// The archive format suggested by a file name, if it is one we can open.
pub fn format_of(name: &str) -> Option<Format> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Some(Format::Zip)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(Format::TarGz)
    } else if lower.ends_with(".tar") {
        Some(Format::Tar)
    } else {
        None
    }
}

/// The name without its archive extension ("photos.tar.gz" -> "photos").
pub fn base_name(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".tar.gz", ".tgz", ".tar", ".zip"] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Unpacks `archive` into the (new) folder `dest`.
pub fn extract(archive: &Path, dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let format = format_of(&name).ok_or_else(|| other("not an archive this app can open"))?;
    fs::create_dir(dest)?;
    let file = BufReader::new(File::open(archive)?);
    match format {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(file).map_err(other)?;
            for i in 0..zip.len() {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let mut entry = zip.by_index(i).map_err(other)?;
                // `enclosed_name` is None for anything that would land outside `dest`.
                let Some(relative) = entry.enclosed_name() else { continue };
                let target = dest.join(relative);
                if entry.is_dir() {
                    fs::create_dir_all(&target)?;
                    continue;
                }
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out = BufWriter::new(File::create(&target)?);
                let n = io::copy(&mut entry, &mut out)?;
                done_bytes.fetch_add(n, Ordering::Relaxed);
            }
            Ok(())
        }
        // The tar crate itself refuses entries that would escape `dest`.
        Format::Tar => tar::Archive::new(file).unpack(dest),
        Format::TarGz => tar::Archive::new(flate2::read::GzDecoder::new(file)).unpack(dest),
    }
}

/// Packs `sources` (files and whole folders) into a new zip at `target`.
pub fn compress(sources: &[PathBuf], target: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    let file = fs::OpenOptions::new().write(true).create_new(true).open(target)?;
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    // (path on disk, name inside the archive)
    let mut pending: Vec<(PathBuf, String)> = sources
        .iter()
        .filter_map(|p| Some((p.clone(), p.file_name()?.to_string_lossy().into_owned())))
        .collect();
    while let Some((path, name)) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if path == target {
            continue; // never pack the archive into itself
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            zip.add_directory(format!("{name}/"), options).map_err(other)?;
            for child in fs::read_dir(&path)?.flatten() {
                pending.push((child.path(), format!("{name}/{}", child.file_name().to_string_lossy())));
            }
        } else if meta.is_file() {
            zip.start_file(name, options).map_err(other)?;
            let n = io::copy(&mut BufReader::new(File::open(&path)?), &mut zip)?;
            done_bytes.fetch_add(n, Ordering::Relaxed);
        }
    }
    zip.finish().map_err(other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(format_of("A.ZIP"), Some(Format::Zip));
        assert_eq!(format_of("x.tar.gz"), Some(Format::TarGz));
        assert_eq!(format_of("x.tgz"), Some(Format::TarGz));
        assert_eq!(format_of("x.tar"), Some(Format::Tar));
        assert_eq!(format_of("x.7z"), None);
        assert_eq!(base_name("photos.tar.gz"), "photos");
        assert_eq!(base_name("My Docs.zip"), "My Docs");
        assert_eq!(base_name(".zip"), ".zip");
    }

    #[test]
    fn zip_round_trip() {
        let d = std::env::temp_dir().join(format!("blitz-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("in/sub/empty")).unwrap();
        fs::write(d.join("in/a.txt"), "alpha").unwrap();
        fs::write(d.join("in/sub/b.bin"), vec![9u8; 70_000]).unwrap();
        fs::write(d.join("loose.txt"), "loose").unwrap();
        let (cancel, bytes) = (AtomicBool::new(false), AtomicU64::new(0));

        let zip_path = d.join("out.zip");
        compress(&[d.join("in"), d.join("loose.txt")], &zip_path, &cancel, &bytes).unwrap();
        assert_eq!(bytes.load(Ordering::Relaxed), 5 + 70_000 + 5);
        // Compressing never overwrites an existing archive.
        assert!(compress(&[d.join("loose.txt")], &zip_path, &cancel, &bytes).is_err());

        let out = d.join("unpacked");
        extract(&zip_path, &out, &cancel, &bytes).unwrap();
        assert_eq!(fs::read_to_string(out.join("in/a.txt")).unwrap(), "alpha");
        assert_eq!(fs::read(out.join("in/sub/b.bin")).unwrap().len(), 70_000);
        assert!(out.join("in/sub/empty").is_dir());
        assert_eq!(fs::read_to_string(out.join("loose.txt")).unwrap(), "loose");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn tar_gz_extracts() {
        let d = std::env::temp_dir().join(format!("blitz-tgz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("in")).unwrap();
        fs::write(d.join("in/note.txt"), "tarred").unwrap();
        let archive = d.join("pack.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(File::create(&archive).unwrap(), flate2::Compression::default());
            let mut tar = tar::Builder::new(gz);
            tar.append_dir_all("in", d.join("in")).unwrap();
            tar.into_inner().unwrap().finish().unwrap();
        }
        let out = d.join("out");
        extract(&archive, &out, &AtomicBool::new(false), &AtomicU64::new(0)).unwrap();
        assert_eq!(fs::read_to_string(out.join("in/note.txt")).unwrap(), "tarred");
        fs::remove_dir_all(&d).unwrap();
    }
}
