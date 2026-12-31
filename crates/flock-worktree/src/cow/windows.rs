//! Local volume capabilities, ReFS block cloning and NTFS directory junctions.
use super::{Backend, blocks, ensure_space, parent_dir};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BLOCK_TOO_MANY_REFERENCES, ERROR_FILE_SYSTEM_LIMITATION, ERROR_INVALID_FUNCTION,
        ERROR_INVALID_PARAMETER, ERROR_NOT_SAME_DEVICE, ERROR_NOT_SUPPORTED,
    },
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetDiskFreeSpaceExW,
        GetDiskFreeSpaceW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
        GetVolumePathNameW, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{
            DUPLICATE_EXTENTS_DATA, FSCTL_DUPLICATE_EXTENTS_TO_FILE, FSCTL_SET_REPARSE_POINT,
            FSCTL_SET_SPARSE,
        },
        SystemServices::{FILE_SUPPORTS_BLOCK_REFCOUNTING, IO_REPARSE_TAG_MOUNT_POINT},
    },
};

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .collect();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    units.push(0);
    Ok(units)
}

pub(super) fn check_space(dir: &Path, needed: u64) -> io::Result<()> {
    let dir = wide(dir)?;
    let mut available = 0;
    // SAFETY: the NUL-terminated directory and caller quota output live through the call.
    if unsafe { GetDiskFreeSpaceExW(dir.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    ensure_space(needed, available)
}

struct Volume {
    guid: [u16; 50],
    ntfs: bool,
    cluster: Option<u64>,
}

// Only opt in on positively identified local volumes. Drive letters and paths
// alone cannot distinguish nested mount points or two drives with equal names.
fn volume(path: &Path) -> Option<Volume> {
    let path = wide(path).ok()?;
    let mut root = vec![0u16; (path.len() + 2).max(261)];
    let mut guid = [0u16; 50];
    let mut name = [0u16; 32];
    let mut flags = 0;
    // SAFETY: all string buffers are NUL-terminated inputs or writable outputs
    // sized in UTF-16 code units. No pointer escapes the synchronous calls.
    unsafe {
        if GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0
            || GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                guid.as_mut_ptr(),
                guid.len() as u32,
            ) == 0
            || GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                name.as_mut_ptr(),
                name.len() as u32,
            ) == 0
        {
            return None;
        }
    }
    let ntfs = name
        .iter()
        .copied()
        .take_while(|&c| c != 0)
        .eq("NTFS".encode_utf16());
    let mut cluster = None;
    if flags & FILE_SUPPORTS_BLOCK_REFCOUNTING != 0 {
        let (mut sectors, mut bytes) = (0u32, 0u32);
        let (mut free, mut total) = (0u32, 0u32);
        // SAFETY: GetVolumePathNameW returned root and all four outputs are valid DWORDs.
        if unsafe {
            GetDiskFreeSpaceW(
                root.as_ptr(),
                &mut sectors,
                &mut bytes,
                &mut free,
                &mut total,
            )
        } != 0
        {
            cluster = sectors
                .checked_mul(bytes)
                .filter(|size| size.is_power_of_two())
                .map(u64::from);
        }
    }
    Some(Volume {
        guid,
        ntfs,
        cluster,
    })
}

pub(crate) fn prefer_junctions(src: &Path, dst: &Path) -> bool {
    volume(parent_dir(dst)).is_some_and(|target| target.ntfs && target.cluster.is_none())
        && volume(src).is_some()
}

pub(super) fn clone_cluster(src: &Path, dst_dir: &Path) -> Option<u64> {
    let target = volume(dst_dir)?;
    let size = target.cluster?;
    (volume(src)?.guid == target.guid).then_some(size)
}

fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|n| n as u32),
        Some(
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED
                | ERROR_NOT_SAME_DEVICE
                | ERROR_INVALID_PARAMETER
                | ERROR_BLOCK_TOO_MANY_REFERENCES
                | ERROR_FILE_SYSTEM_LIMITATION
        )
    )
}

pub(super) fn copy_file(
    src: &mut File,
    dst: &mut File,
    parent: &Path,
    cluster: Option<u64>,
) -> io::Result<Backend> {
    let len = src.metadata()?.len();
    let mut cloned = 0;
    if let Some(size) = cluster.filter(|size| len >= *size) {
        let mut returned = 0;
        // A sparse destination permits extending EOF without reserving the
        // full source length, and is required when the source itself is sparse.
        // SAFETY: the destination is open for writing. No input means set sparse.
        let sparse = unsafe {
            DeviceIoControl(
                dst.as_raw_handle(),
                FSCTL_SET_SPARSE,
                null(),
                0,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        };
        if sparse != 0 {
            cloned = blocks::clone_ranges(len, size, |offset, count| {
                dst.set_len(offset + count)?;
                let range = DUPLICATE_EXTENTS_DATA {
                    FileHandle: src.as_raw_handle(),
                    SourceFileOffset: offset as i64,
                    TargetFileOffset: offset as i64,
                    ByteCount: count as i64,
                };
                // SAFETY: both handles, the typed range and the DWORD output live
                // until this synchronous call returns. There is no output buffer.
                if unsafe {
                    DeviceIoControl(
                        dst.as_raw_handle(),
                        FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                        (&range as *const DUPLICATE_EXTENTS_DATA).cast(),
                        size_of_val(&range) as u32,
                        null_mut(),
                        0,
                        &mut returned,
                        null_mut(),
                    )
                } != 0
                {
                    return Ok(true);
                }
                let err = io::Error::last_os_error();
                if unsupported(&err) {
                    Ok(false)
                } else {
                    Err(err)
                }
            })?;
        } else {
            let err = io::Error::last_os_error();
            if !unsupported(&err) {
                return Err(err);
            }
        }
    }
    blocks::finish_copy(src, dst, len, cloned, |needed| check_space(parent, needed))?;
    Ok(if cloned > 0 {
        Backend::WindowsBlockClone
    } else {
        Backend::FallbackCopy
    })
}

/// Create the mount-point reparse record used by mklink /J without invoking cmd.exe.
pub(crate) fn junction(target: &Path, dst: &Path) -> io::Result<()> {
    let path = std::path::absolute(parent_dir(dst).join(target))?;
    let skip = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => 0,
            Prefix::VerbatimDisk(_) => 4,
            _ => return Err(io::ErrorKind::Unsupported.into()),
        },
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let print: Vec<u16> = path.as_os_str().encode_wide().skip(skip).collect();
    let substitute: Vec<_> = "\\??\\"
        .encode_utf16()
        .chain(print.iter().copied())
        .collect();
    // REPARSE_DATA_BUFFER has an eight-byte header, four byte-count fields
    // and two NUL-terminated UTF-16 names. Lengths exclude their terminators.
    let bytes = 16 + 2 * (substitute.len() + print.len() + 2);
    if bytes > MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize || print.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let sub_len = (2 * substitute.len()) as u16;
    let mut data = vec![
        IO_REPARSE_TAG_MOUNT_POINT as u16,
        (IO_REPARSE_TAG_MOUNT_POINT >> 16) as u16,
        (bytes - 8) as u16,
        0,
        0,
        sub_len,
        sub_len + 2,
        (2 * print.len()) as u16,
    ];
    data.extend(substitute);
    data.push(0);
    data.extend(print);
    data.push(0);

    fs::create_dir(dst)?;
    let result = (|| {
        let dir = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dst)?;
        if super::is_link_or_junction(&dir.metadata()?) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let mut returned = 0;
        // SAFETY: data owns the indicated number of bytes and the open handle refers to
        // the new directory itself. Neither pointer is retained by the call.
        if unsafe {
            DeviceIoControl(
                dir.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                bytes as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir(dst);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_space_is_rejected_on_destination_volume() {
        let temp = tempfile::tempdir().unwrap();
        check_space(temp.path(), 1).unwrap();
        assert_eq!(
            check_space(temp.path(), u64::MAX).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
    }

    #[test]
    fn never_mask_quota_or_access_errors_as_unsupported() {
        for e in [
            ERROR_INVALID_FUNCTION,
            ERROR_NOT_SUPPORTED,
            ERROR_NOT_SAME_DEVICE,
        ] {
            assert!(unsupported(&io::Error::from_raw_os_error(e as i32)));
        }
        for e in [5, 39, 112] {
            assert!(!unsupported(&io::Error::from_raw_os_error(e)));
        }
    }

    #[test]
    fn local_ntfs_junction_is_a_leaf_even_with_shell_characters() {
        let tmp = tempfile::tempdir().unwrap();
        let vol = volume(tmp.path()).expect("local test volume");
        if !vol.ntfs || vol.cluster.is_some() {
            return;
        }
        assert!(prefer_junctions(tmp.path(), &tmp.path().join("child")));
        let target = tmp.path().join("源 & %TEMP% (one)");
        let dst = tmp.path().join("node_modules");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"test").unwrap();
        junction(&target, &dst).unwrap();
        assert!(super::super::is_link_or_junction(
            &dst.symlink_metadata().unwrap()
        ));
        assert_eq!(fs::read(dst.join("keep")).unwrap(), b"test");
        assert!(junction(&target, &dst).is_err());
        super::super::MEASURED_DIRS.take();
        super::super::disk_usage(&dst).unwrap();
        assert!(super::super::MEASURED_DIRS.take().is_empty());
        fs::remove_dir(&dst).unwrap();
        assert!(target.join("keep").exists());
    }
}
