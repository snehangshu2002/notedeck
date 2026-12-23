//! Optional high-fidelity preview for legacy / OpenDocument office files
//! (.doc .odt .rtf .ppt .odp, and .pptx on request) by converting them to PDF
//! with LibreOffice, if it is installed. Results are cached.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use crate::library::stamp;
use crate::proc::plain_path;

pub fn find_soffice() -> Option<PathBuf> {
    let candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\Program Files\LibreOffice\program\soffice.exe",
            r"C:\Program Files (x86)\LibreOffice\program\soffice.exe",
        ]
    } else if cfg!(target_os = "macos") {
        &["/Applications/LibreOffice.app/Contents/MacOS/soffice"]
    } else {
        &["/usr/bin/soffice", "/usr/bin/libreoffice", "/usr/local/bin/soffice", "/snap/bin/libreoffice", "/opt/libreoffice/program/soffice"]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.exists()).or_else(|| crate::latex::find_program("soffice"))
}

fn file_url(path: &str) -> String {
    const KEEP: percent_encoding::AsciiSet =
        percent_encoding::NON_ALPHANUMERIC.remove(b'/').remove(b':').remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    let path = path.replace('\\', "/");
    format!("file:///{}", percent_encoding::utf8_percent_encode(path.trim_start_matches('/'), &KEEP))
}

pub fn to_pdf(src: &Path, cache_dir: &Path) -> Result<PathBuf, String> {
    let soffice = find_soffice().ok_or("LibreOffice is not installed, so this file type can't be previewed. Use “Open externally”.")?;
    let (mtime, size) = stamp(src).ok_or("File not found")?;
    let mut h = DefaultHasher::new();
    (src, mtime, size).hash(&mut h);
    let out_dir = cache_dir.join("pdf").join(format!("{:016x}", h.finish()));
    let stem = src.file_stem().ok_or("Bad file name")?.to_string_lossy().into_owned();
    let pdf = out_dir.join(format!("{stem}.pdf"));
    if pdf.exists() {
        return Ok(pdf);
    }
    std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    // A private profile dir lets the conversion run even while LibreOffice is open.
    let profile_url = file_url(&plain_path(&cache_dir.join("lo-profile")).to_string_lossy());
    let status = crate::proc::command(soffice)
        .arg(format!("-env:UserInstallation={profile_url}"))
        .args(["--headless", "--norestore", "--convert-to", "pdf", "--outdir"])
        .arg(plain_path(&out_dir))
        .arg(plain_path(src))
        .output()
        .map_err(|e| format!("Could not run LibreOffice: {e}"))?;
    if pdf.exists() {
        Ok(pdf)
    } else {
        Err(format!(
            "LibreOffice conversion failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_profile_folder_is_a_valid_address() {
        assert_eq!(super::file_url("/home/ana/50% #1/lo"), "file:///home/ana/50%25%20%231/lo");
        assert_eq!(super::file_url(r"C:\Users\ana\lo"), "file:///C:/Users/ana/lo");
    }
}
