//! The only libarchive bindings in LANReading. This binary enables only RAR
//! readers. All input comes from an already open file. No external filters.
use lanreading::{Error, Result, decoder::safe_name};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::{fs::File, io, os::unix::fs::FileExt, rc::Rc};

type Handle = *mut c_void;

#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> Handle;
    fn archive_read_support_format_rar(reader: Handle) -> c_int;
    fn archive_read_support_format_rar5(reader: Handle) -> c_int;
    fn archive_read_open2(
        reader: Handle,
        data: Handle,
        open: Option<unsafe extern "C" fn(Handle, Handle) -> c_int>,
        read: unsafe extern "C" fn(Handle, Handle, *mut *const c_void) -> isize,
        skip: unsafe extern "C" fn(Handle, Handle, i64) -> i64,
        close: Option<unsafe extern "C" fn(Handle, Handle) -> c_int>,
    ) -> c_int;
    fn archive_read_next_header(reader: Handle, entry: *mut Handle) -> c_int;
    fn archive_entry_filetype(entry: Handle) -> libc::mode_t;
    fn archive_entry_is_encrypted(entry: Handle) -> c_int;
    fn archive_entry_hardlink(entry: Handle) -> *const c_char;
    fn archive_entry_symlink(entry: Handle) -> *const c_char;
    fn archive_entry_pathname_utf8(entry: Handle) -> *const c_char;
    fn archive_entry_size_is_set(entry: Handle) -> c_int;
    fn archive_entry_size(entry: Handle) -> i64;
    fn archive_read_data(reader: Handle, out: *mut u8, len: usize) -> isize;
    fn archive_read_free(reader: Handle) -> c_int;
}

pub(super) fn init_locale() -> bool {
    // SAFETY: This helper has one thread, and the locale string is static.
    unsafe { !libc::setlocale(libc::LC_CTYPE, c"C.UTF-8".as_ptr()).is_null() }
}

// Passing descriptors over a Unix socket shares the file offset. A large
// page retry or cancelled preload must not move another worker's cursor.
struct Input {
    file: Rc<File>,
    size: u64,
    offset: u64,
    buffer: Box<[u8]>,
}

unsafe extern "C" fn read_block(_: Handle, data: Handle, out: *mut *const c_void) -> isize {
    // SAFETY: Reader owns this stable allocation until archive_read_free returns.
    // libarchive calls us synchronously and supplies a writable block pointer.
    let input = unsafe { &mut *data.cast::<Input>() };
    let amount = (input.size - input.offset).min(input.buffer.len() as u64) as usize;
    if amount == 0 {
        return 0;
    }
    match input
        .file
        .read_at(&mut input.buffer[..amount], input.offset)
    {
        Ok(0) | Err(_) => -1,
        Ok(n) => {
            input.offset += n as u64;
            // SAFETY: This buffer remains valid until the next read callback.
            unsafe { *out = input.buffer.as_ptr().cast() };
            n as isize
        }
    }
}

unsafe extern "C" fn skip_block(_: Handle, data: Handle, request: i64) -> i64 {
    // SAFETY: The same exclusive callback lifetime applies as in read_block.
    let input = unsafe { &mut *data.cast::<Input>() };
    let amount = (request.max(0) as u64).min(input.size - input.offset);
    input.offset += amount;
    amount as i64
}

pub(super) struct Reader {
    handle: Handle,
    input: *mut Input,
}
pub(super) struct Entry {
    pub name: String,
    pub size: u64,
    pub directory: bool,
}

impl Reader {
    pub fn open(file: Rc<File>, size: u64) -> Result<Self> {
        // SAFETY: The owned archive handle is checked and freed once by Drop.
        // The callbacks use the boxed input, whose address is stable across moves.
        unsafe {
            let handle = archive_read_new();
            if handle.is_null() {
                return Err(Error::Archive);
            }
            let reader = Self {
                handle,
                input: Box::into_raw(Box::new(Input {
                    file,
                    size,
                    offset: 0,
                    buffer: vec![0; 64 * 1024].into_boxed_slice(),
                })),
            };
            let data = reader.input.cast();
            if archive_read_support_format_rar(handle) != 0
                || archive_read_support_format_rar5(handle) != 0
                || archive_read_open2(handle, data, None, read_block, skip_block, None) != 0
            {
                return Err(Error::Archive);
            }
            Ok(reader)
        }
    }

    pub fn next(&mut self) -> Result<Option<Entry>> {
        let mut entry = ptr::null_mut();
        // SAFETY: libarchive owns each header until the next read. Copy the name
        // and scalar fields immediately. No pointers escape this call.
        unsafe {
            match archive_read_next_header(self.handle, &mut entry) {
                1 => return Ok(None), // ARCHIVE_EOF
                0 if !entry.is_null() => (),
                _ => return Err(Error::Archive),
            }
            let directory = match archive_entry_filetype(entry) {
                libc::S_IFDIR => true,
                libc::S_IFREG => false,
                _ => return Err(Error::UnsafePath),
            };
            if !archive_entry_hardlink(entry).is_null() || !archive_entry_symlink(entry).is_null() {
                return Err(Error::UnsafePath);
            }
            if archive_entry_is_encrypted(entry) != 0 || archive_entry_size_is_set(entry) == 0 {
                return Err(Error::Archive);
            }
            let size = u64::try_from(archive_entry_size(entry)).map_err(|_| Error::Archive)?;
            let name = archive_entry_pathname_utf8(entry);
            if name.is_null() {
                return Err(Error::UnsafePath);
            }
            let name = CStr::from_ptr(name)
                .to_str()
                .map_err(|_| Error::UnsafePath)?;
            let name = name.replace('\\', "/");
            if !safe_name(name.as_bytes())
                || name.chars().any(char::is_control)
                || (!directory && name.ends_with('/'))
            {
                return Err(Error::UnsafePath);
            }
            Ok(Some(Entry {
                name,
                size,
                directory,
            }))
        }
    }
}

impl io::Read for Reader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: The writable buffer is valid for the supplied length.
        let n = unsafe { archive_read_data(self.handle, buffer.as_mut_ptr(), buffer.len()) };
        usize::try_from(n)
            .ok()
            .filter(|&n| n <= buffer.len())
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: This is the sole owner of the live reader handle.
        unsafe {
            archive_read_free(self.handle);
            // No further callbacks can run. Reclaim the Box from Reader::open.
            drop(Box::from_raw(self.input));
        }
    }
}
