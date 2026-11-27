//! Tiny append-only diagnostic log at `<config dir>/bluestream.log`
//! (the desktop app has no console).

use std::io::Write;

pub fn line(msg: impl AsRef<str>) {
    let path = crate::config::config_dir().join("bluestream.log");
    let _ = std::fs::create_dir_all(crate::config::config_dir());
    // Keep the file small: start over once it passes 1 MB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{}] {}", crate::service::now().0, msg.as_ref());
    }
}
