//! Read RAR members in memory through libarchive.
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
};
type Handle = *mut c_void;
#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> Handle;
    fn archive_read_free(a: Handle) -> c_int;
    fn archive_read_support_format_rar(a: Handle) -> c_int;
    fn archive_read_support_format_rar5(a: Handle) -> c_int;
    fn archive_read_open_filename(a: Handle, path: *const c_char, block: usize) -> c_int;
    fn archive_read_next_header(a: Handle, entry: *mut Handle) -> c_int;
    fn archive_entry_pathname(entry: Handle) -> *const c_char;
    fn archive_read_data(a: Handle, buf: *mut c_void, len: usize) -> isize;
}
struct Reader(Handle);
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            archive_read_free(self.0);
        }
    }
}
impl Reader {
    fn open(path: &Path) -> Result<Self, String> {
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        unsafe {
            let a = archive_read_new();
            if a.is_null() {
                return Err("Cannot allocate archive reader".into());
            }
            let reader = Self(a);
            archive_read_support_format_rar(a);
            archive_read_support_format_rar5(a);
            if archive_read_open_filename(a, name.as_ptr(), 65536) != 0 {
                return Err("Cannot open RSN archive".into());
            }
            Ok(reader)
        }
    }
    fn next(&mut self) -> Result<Option<String>, String> {
        unsafe {
            loop {
                let mut entry = ptr::null_mut();
                match archive_read_next_header(self.0, &mut entry) {
                    1 => return Ok(None),
                    0 => {}
                    _ => return Err("Unreadable RSN member".into()),
                }
                let p = archive_entry_pathname(entry);
                if !p.is_null() {
                    let name = CStr::from_ptr(p).to_string_lossy();
                    if name.to_ascii_lowercase().ends_with(".spc") {
                        return Ok(Some(name.into_owned()));
                    }
                }
            }
        }
    }
}
pub fn members(path: &Path) -> Result<Vec<String>, String> {
    let mut a = Reader::open(path)?;
    let mut names = vec![];
    while let Some(n) = a.next()? {
        names.push(n)
    }
    if names.is_empty() {
        return Err("No SPC tracks in archive".into());
    }
    Ok(names)
}
pub fn read(path: &Path, member: Option<&str>) -> Result<Vec<u8>, String> {
    let mut a = Reader::open(path)?;
    while let Some(name) = a.next()? {
        if member.is_none_or(|m| m == name) {
            let mut data = vec![];
            let mut buf = [0u8; 8192];
            loop {
                let n = unsafe { archive_read_data(a.0, buf.as_mut_ptr().cast(), buf.len()) };
                if n == 0 {
                    return Ok(data);
                }
                if n < 0 || data.len() > 16 * 1024 * 1024 {
                    return Err("Unreadable or oversized SPC member".into());
                }
                data.extend_from_slice(&buf[..n as usize]);
            }
        }
    }
    Err("SPC track missing from archive".into())
}
