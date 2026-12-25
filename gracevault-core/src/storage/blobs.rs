//! Zstd keyframe/delta compression and atomic read-only-preserving file writes.

use super::{
    Result, StorageError, WriteReport, FAIL_NEXT_CLEAR_READONLY, FAIL_NEXT_READONLY_RESTORE,
    FAIL_NEXT_TMP_WRITE, TMP_COUNTER, ZSTD_WINDOW_LOG,
};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use zstd_safe::{CCtx, CParameter, DCtx, DParameter};

/// Compress a standalone keyframe using Zstd with Long Distance Matching.
pub fn compress_keyframe(data: &[u8]) -> Result<Vec<u8>> {
    let mut cctx = CCtx::create();
    cctx.set_parameter(CParameter::CompressionLevel(15))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::WindowLog(ZSTD_WINDOW_LOG))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let bound = zstd_safe::compress_bound(data.len());
    let mut out = vec![0u8; bound];
    let written = cctx
        .compress2(&mut out, data)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// Decompress a standalone keyframe.
pub fn decompress_keyframe(compressed: &[u8], expected_size: usize) -> Result<Vec<u8>> {
    let mut dctx = DCtx::create();
    dctx.set_parameter(DParameter::WindowLogMax(ZSTD_WINDOW_LOG + 1))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let mut out = vec![0u8; expected_size];
    let written = dctx
        .decompress(&mut out, compressed)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// Compress `target` as a byte-level Zstd delta referencing `base` via `ref_prefix` + LDM.
pub fn compress_delta(base: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    let mut cctx = CCtx::create();
    cctx.set_parameter(CParameter::CompressionLevel(12))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::WindowLog(ZSTD_WINDOW_LOG))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.ref_prefix(base)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let bound = zstd_safe::compress_bound(target.len());
    let mut out = vec![0u8; bound];
    let written = cctx
        .compress2(&mut out, target)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// Reconstruct `target` from `base` + `delta` via `ref_prefix`.
pub fn decompress_delta(base: &[u8], delta: &[u8], expected_size: usize) -> Result<Vec<u8>> {
    let mut dctx = DCtx::create();
    dctx.set_parameter(DParameter::WindowLogMax(ZSTD_WINDOW_LOG + 1))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    dctx.ref_prefix(base)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let mut out = vec![0u8; expected_size];
    let written = dctx
        .decompress(&mut out, delta)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// True if the file begins with the JPEG SOI marker (`FF D8 FF`).
pub(super) fn is_jpeg_payload(path: &Path) -> bool {
    let mut head = [0u8; 3];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map(|_| head == [0xFF, 0xD8, 0xFF])
        .unwrap_or(false)
}

/// Base temp path used for save-file writes. The suffix is *appended*, never
/// substituted (`with_extension` would collapse `.sl2` and `.co2` onto one name).
pub(super) fn temp_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".gvtmp");
    PathBuf::from(os)
}

/// Unique temp path for one atomic write: `<dest>.gvtmp.<pid>.<counter>`.
/// Two concurrent writers (or a stale temp from a crash) never collide.
pub(super) fn unique_temp_path_for(dest: &Path) -> PathBuf {
    let base = temp_path_for(dest);
    let mut os = base.into_os_string();
    os.push(format!(
        ".{}.{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    PathBuf::from(os)
}

pub(super) fn restore_readonly_attr(dest: &Path, readonly: bool) -> std::io::Result<()> {
    let mut perms = fs::metadata(dest)?.permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(dest, perms)
}

/// Atomically write `data` to `dest` while preserving the destination's original
/// read-only attribute, with precise failure semantics:
///
/// 1. Record the original attribute (destination missing = rebuild, not read-only).
/// 2. Write a uniquely named temp file in the same directory, then `sync_all`.
/// 3. If the original destination was read-only, clear read-only on it.
/// 4. `rename(tmp, dest)` — this is the commit point.
/// 5. If the original was read-only, set read-only on the new destination.
///
/// * Any failure **before** the rename leaves the destination bytes untouched; if the
///   read-only attribute had already been cleared it is restored first, and the error
///   text states whether it was restored. The temp file is cleaned up.
/// * A failure to restore read-only **after** a successful rename is a *success*:
///   `Ok(WriteReport { warning: Some(..), .. })`.
/// * A missing destination (rebuild) never inherits/sets read-only.
pub fn atomic_write_preserving_readonly(dest: &Path, data: &[u8]) -> Result<WriteReport> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    // Record the original attribute. A missing destination is a rebuild.
    let original_meta = match fs::metadata(dest) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            return Err(StorageError::AtomicWriteFailed {
                reason: format!("无法读取目标 {} 的属性：{e}", dest.display()),
                readonly_note: String::new(),
            });
        }
    };
    let was_readonly = original_meta
        .as_ref()
        .map(|m| m.permissions().readonly())
        .unwrap_or(false);

    let tmp = unique_temp_path_for(dest);
    let write_res = (|| -> std::io::Result<()> {
        if FAIL_NEXT_TMP_WRITE.with(|c| c.replace(false)) {
            return Err(std::io::Error::new(
                ErrorKind::Other,
                "injected tmp write failure",
            ));
        }
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(StorageError::AtomicWriteFailed {
            reason: format!(
                "写入临时文件 {} 失败（目标文件字节未改动）：{e}",
                tmp.display()
            ),
            readonly_note: String::new(),
        });
    }

    if was_readonly {
        let cleared = (|| -> std::io::Result<()> {
            if FAIL_NEXT_CLEAR_READONLY.with(|c| c.replace(false)) {
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "injected readonly clear failure",
                ));
            }
            let mut perms = fs::metadata(dest)?.permissions();
            perms.set_readonly(false);
            fs::set_permissions(dest, perms)
        })();
        if let Err(e) = cleared {
            let _ = fs::remove_file(&tmp);
            // Clearing failed, so the original read-only attribute should still be
            // in place; if it is somehow not, try to restore it and say so.
            let note = match fs::metadata(dest) {
                Ok(m) if m.permissions().readonly() => "；目标只读属性保持不变".to_string(),
                _ => match restore_readonly_attr(dest, true) {
                    Ok(()) => "；原只读属性已恢复".to_string(),
                    Err(re) => format!("；警告：原只读属性未能恢复（{re}）"),
                },
            };
            return Err(StorageError::AtomicWriteFailed {
                reason: format!("无法清除目标只读属性（目标文件字节未改动）：{e}"),
                readonly_note: note,
            });
        }
    }

    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        let readonly_note = if was_readonly {
            match restore_readonly_attr(dest, true) {
                Ok(()) => "；原只读属性已恢复".to_string(),
                Err(re) => format!("；警告：目标文件字节未改动，但原只读属性未能恢复（{re}）"),
            }
        } else {
            String::new()
        };
        return Err(StorageError::AtomicWriteFailed {
            reason: format!(
                "重命名临时文件到目标 {} 失败（目标文件字节未改动）：{e}",
                dest.display()
            ),
            readonly_note,
        });
    }

    // Rename succeeded: the write is committed from here on.
    let mut warning = None;
    if was_readonly {
        let restore_result: std::io::Result<()> =
            if FAIL_NEXT_READONLY_RESTORE.with(|c| c.replace(false)) {
                let _ = restore_readonly_attr(dest, true);
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "injected readonly restore failure",
                ))
            } else {
                restore_readonly_attr(dest, true)
            };
        if let Err(e) = restore_result {
            warning = Some(format!(
                "目标文件已成功写入，但只读属性未能恢复（{}）：{e}",
                dest.display()
            ));
        }
    }
    Ok(WriteReport {
        dest: dest.to_string_lossy().into_owned(),
        bytes_written: data.len() as u64,
        was_readonly,
        warning,
    })
}

/// Legacy convenience wrapper: like [`atomic_write_preserving_readonly`] but
/// returns only `Result<()>` (post-commit read-only warnings are logged).
pub fn atomic_write(dest: &Path, data: &[u8]) -> Result<()> {
    let report = atomic_write_preserving_readonly(dest, data)?;
    if let Some(w) = report.warning {
        eprintln!("[er-save-storage] {w}");
    }
    Ok(())
}

