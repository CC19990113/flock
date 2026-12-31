//! ReFS range planning and byte fallback, also exercised on non-Windows hosts.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

/// Return the cloned prefix. Any unsupported range restarts from byte zero.
pub(super) fn clone_ranges(
    len: u64,
    cluster: u64,
    mut duplicate: impl FnMut(u64, u64) -> io::Result<bool>,
) -> io::Result<u64> {
    // Each FSCTL range must be aligned on both ends and strictly below 4 GiB.
    const CHUNK: u64 = 1 << 30;
    if !cluster.is_power_of_two() || cluster > CHUNK || len > i64::MAX as u64 {
        return Ok(0);
    }
    let aligned = len - len % cluster;
    let mut offset = 0;
    while offset < aligned {
        let bytes = (aligned - offset).min(CHUNK);
        if !duplicate(offset, bytes)? {
            return Ok(0);
        }
        offset += bytes;
    }
    Ok(offset)
}

pub(super) fn finish_copy(
    src: &mut File,
    dst: &mut File,
    len: u64,
    cloned: u64,
    check: impl FnOnce(u64) -> io::Result<()>,
) -> io::Result<()> {
    // A rejected extent can leave an extended destination or a cloned prefix.
    dst.set_len(cloned)?;
    let rest = len - cloned;
    if rest == 0 {
        return Ok(());
    }
    check(rest)?;
    src.seek(SeekFrom::Start(cloned))?;
    dst.seek(SeekFrom::Start(cloned))?;
    if io::copy(&mut src.take(rest), dst)? != rest {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn large_extents_are_aligned_and_never_reach_four_gib() {
        for cluster in [4096u64, 65536] {
            let len = (9u64 << 30) + cluster + 37;
            let mut end = 0;
            let count = clone_ranges(len, cluster, |offset, size| {
                assert_eq!(offset, end);
                assert!(size > 0 && size < (4u64 << 30));
                assert_eq!(size % cluster, 0);
                end += size;
                Ok(true)
            })
            .unwrap();
            assert_eq!(count, end);
            assert_eq!(end, len - 37);
        }
        assert_eq!(clone_ranges(4095, 4096, |_, _| unreachable!()).unwrap(), 0);
        assert_eq!(clone_ranges(0, 4096, |_, _| unreachable!()).unwrap(), 0);
    }

    #[test]
    fn unsupported_second_range_restarts_copy_but_io_errors_propagate() {
        let n = clone_ranges(6u64 << 30, 4096, |offset, _| Ok(offset == 0)).unwrap();
        assert_eq!(n, 0);
        let error =
            clone_ranges(4096, 4096, |_, _| Err(io::ErrorKind::StorageFull.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    }

    #[test]
    fn byte_fallback_resets_partial_output_and_checks_space_before_writing() {
        for cloned in [0, 4096] {
            let mut src = tempfile::tempfile().unwrap();
            let mut dst = tempfile::tempfile().unwrap();
            let data = vec![3u8; 4099];
            src.write_all(&data).unwrap();
            dst.write_all(&data[..4096]).unwrap();
            dst.write_all(b"stale partial data").unwrap();
            let err = finish_copy(&mut src, &mut dst, data.len() as u64, cloned, |needed| {
                assert_eq!(needed, data.len() as u64 - cloned);
                Err(io::ErrorKind::StorageFull.into())
            })
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::StorageFull);
            assert_eq!(dst.metadata().unwrap().len(), cloned);
            finish_copy(&mut src, &mut dst, data.len() as u64, cloned, |_| Ok(())).unwrap();
            dst.rewind().unwrap();
            let mut result = vec![];
            dst.read_to_end(&mut result).unwrap();
            assert_eq!(result, data);
        }
    }
}
