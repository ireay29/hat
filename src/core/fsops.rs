use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io::{self, Read, Write},
    mem::MaybeUninit,
    os::unix::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::store::digest;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Id {
    pub device: u64,
    pub inode: u64,
}

impl Id {
    pub(super) fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Stamp {
    pub id: Id,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
}

pub struct FileContent {
    pub mode: u32,
    pub stamp: Stamp,
    pub bytes: Vec<u8>,
}

pub(super) struct FileDigest {
    pub stamp: Stamp,
    pub mode: u32,
    pub privately_owned: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Node {
    File(Id),
    Directory(Id),
    Other(&'static str),
}

pub enum Entry<T = FileContent> {
    File(T),
    Directory,
    Other,
}

pub struct Dir(File);

#[derive(Default)]
pub(super) struct FilenameRules {
    ignore_case: bool,
    normalize_unicode: bool,
}

impl FilenameRules {
    pub(super) fn key(&self, name: &str) -> String {
        if name.is_ascii() {
            return if self.ignore_case {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
        }
        if self.normalize_unicode {
            let nfd = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
            let decomposed = nfd.normalize(name);
            if self.ignore_case {
                let folded = icu_casemap::CaseMapper::new().fold_string(&decomposed);
                return nfd.normalize(&folded).into_owned();
            }
            return decomposed.into_owned();
        }
        if self.ignore_case {
            icu_casemap::CaseMapper::new()
                .fold_string(name)
                .into_owned()
        } else {
            name.to_owned()
        }
    }
}

impl Dir {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err(io::Error::other("expected an absolute directory path"));
        }
        // Open each component independently so no symlink is followed.
        let root = unsafe { libc::open(c"/".as_ptr(), DIR_FLAGS) };
        Self(owned(root)?).descend(components)
    }

    pub fn branch(&self, path: &Path) -> io::Result<Self> {
        Self(self.0.try_clone()?).descend(path.components())
    }

    fn descend(mut self, components: std::path::Components<'_>) -> io::Result<Self> {
        for component in components {
            let Component::Normal(name) = component else {
                return Err(io::Error::other("unsafe directory component"));
            };
            self = Self(self.open_at(name, DIR_FLAGS, 0)?);
        }
        Ok(self)
    }

    pub(super) fn filename_rules(&self) -> FilenameRules {
        #[cfg(target_os = "macos")]
        {
            let fd = self.0.as_raw_fd();
            let mut info = MaybeUninit::<libc::statfs>::uninit();
            let normalize_unicode = if unsafe { libc::fstatfs(fd, info.as_mut_ptr()) } == 0 {
                // fstatfs fills this buffer and returns a NUL-terminated filesystem name.
                let info = unsafe { info.assume_init() };
                // APFS compares canonical Unicode spellings even on case-sensitive volumes.
                unsafe { CStr::from_ptr(info.f_fstypename.as_ptr()) }.to_bytes() == b"apfs"
            } else {
                false
            };
            FilenameRules {
                ignore_case: unsafe { libc::fpathconf(fd, libc::_PC_CASE_SENSITIVE) } == 0,
                normalize_unicode,
            }
        }
        #[cfg(not(target_os = "macos"))]
        FilenameRules::default()
    }

    pub fn id(&self) -> io::Result<Id> {
        Ok(Id::from_metadata(&self.0.metadata()?))
    }

    pub(super) fn max_filename_bytes(&self) -> Option<usize> {
        usize::try_from(unsafe { libc::fpathconf(self.0.as_raw_fd(), libc::_PC_NAME_MAX) }).ok()
    }

    pub fn is_private_reservation(&self, mode: u32) -> io::Result<bool> {
        Ok(self.owned_permissions()? == Some(mode))
    }

    pub(super) fn owned_permissions(&self) -> io::Result<Option<u32>> {
        let metadata = self.0.metadata()?;
        #[cfg(target_os = "macos")]
        if access_control::for_fd(self.0.as_raw_fd())? {
            return Ok(None);
        }
        Ok((metadata.uid() == unsafe { libc::geteuid() }).then_some(metadata.mode() & 0o7777))
    }

    pub fn enable_staging_writes(&self) -> io::Result<()> {
        check(unsafe { libc::fchmod(self.0.as_raw_fd(), 0o700) })?;
        self.sync()
    }

    pub fn lock(&self) -> io::Result<()> {
        // This lock belongs to the opened directory, so even callers with different
        // Hat data directories cannot change the same project concurrently.
        check(unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) })
    }

    /// Hold a shared lock for the lifetime of this directory handle.
    pub fn try_read_lock(&self) -> io::Result<bool> {
        match check(unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) }) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn parent<'a>(&self, path: &'a Path) -> io::Result<(Self, &'a OsStr)> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("expected a file name"))?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("expected a relative path"))?;
        Ok((self.branch(parent)?, name))
    }

    pub fn node(&self, name: &OsStr) -> io::Result<Option<Node>> {
        let name = component(name)?;
        let mut info = MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                info.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // fstatat filled the structure after a successful return.
        let info = unsafe { info.assume_init() };
        let id = Id {
            device: info.st_dev as u64,
            inode: info.st_ino,
        };
        let node = match info.st_mode & libc::S_IFMT {
            libc::S_IFREG => Node::File(id),
            libc::S_IFDIR => Node::Directory(id),
            libc::S_IFLNK => Node::Other("symbolic link"),
            _ => Node::Other("special file"),
        };
        Ok(Some(node))
    }

    pub fn entry(&self, path: &Path) -> io::Result<Option<Entry>> {
        let (parent, name) = match self.parent(path) {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        parent.read_entry(name, |id| parent.read_file(name, id, None))
    }

    fn read_entry<T>(
        &self,
        name: &OsStr,
        read: impl FnOnce(Id) -> io::Result<T>,
    ) -> io::Result<Option<Entry<T>>> {
        match self.node(name)? {
            None => Ok(None),
            Some(Node::Directory(_)) => Ok(Some(Entry::Directory)),
            Some(Node::Other(_)) => Ok(Some(Entry::Other)),
            Some(Node::File(id)) => Ok(Some(Entry::File(read(id)?))),
        }
    }

    pub(super) fn entry_digest(&self, name: &OsStr) -> io::Result<Option<Entry<Stamp>>> {
        self.read_entry(name, |id| self.read_digest(name, id).map(|file| file.stamp))
    }

    pub(super) fn read_digest(&self, name: &OsStr, id: Id) -> io::Result<FileDigest> {
        self.read_checked(name, id, |file, _| {
            let mut hash = Sha256::new();
            io::copy(file, &mut hash)?;
            let info = file.metadata()?;
            Ok(FileDigest {
                stamp: Stamp {
                    id,
                    sha256: format!("{:x}", hash.finalize()),
                    executable: info.mode() & 0o111 != 0,
                },
                mode: info.mode() & 0o7777,
                privately_owned: info.uid() == unsafe { libc::geteuid() } && info.nlink() == 1,
            })
        })
    }

    pub(super) fn read_file(
        &self,
        name: &OsStr,
        expected: Id,
        limit: Option<u64>,
    ) -> io::Result<FileContent> {
        let (bytes, mode) = self.read_checked(name, expected, |file, size| {
            let mut bytes = Vec::new();
            if let Some(limit) = limit {
                let too_large = || io::Error::other("unmanaged file is too large to preview");
                if size > limit {
                    return Err(too_large());
                }
                file.take(limit + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > limit {
                    return Err(too_large());
                }
            } else {
                file.read_to_end(&mut bytes)?;
            }
            Ok((bytes, file.metadata()?.mode() & 0o777))
        })?;
        Ok(FileContent {
            mode,
            stamp: Stamp {
                id: expected,
                sha256: digest(&bytes),
                executable: mode & 0o111 != 0,
            },
            bytes,
        })
    }

    fn read_checked<T>(
        &self,
        name: &OsStr,
        expected: Id,
        read: impl FnOnce(&mut File, u64) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut file = self.open_at(
            name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0,
        )?;
        let before = file.metadata()?;
        if Id::from_metadata(&before) != expected || !before.is_file() {
            return Err(io::Error::other("file identity changed while opening"));
        }
        let value = read(&mut file, before.len())?;
        let after = file.metadata()?;
        let same_contents = (
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) == (
            after.len(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        );
        if !same_contents || !matches!(self.node(name)?, Some(Node::File(id)) if id == expected) {
            return Err(io::Error::other("file changed while reading"));
        }
        Ok(value)
    }

    fn open_at(&self, name: &OsStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
        let name = component(name)?;
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags,
                mode as libc::c_uint,
            )
        };
        owned(fd)
    }

    pub fn write_new(&self, name: &OsStr, bytes: &[u8], mode: u32) -> io::Result<Stamp> {
        let mut file = self.open_at(
            name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )?;
        let id = Id::from_metadata(&file.metadata()?);
        let written = file
            .write_all(bytes)
            .and_then(|()| {
                if mode != 0o600 {
                    check(unsafe { libc::fchmod(file.as_raw_fd(), (mode & 0o777) as libc::mode_t) })
                } else {
                    Ok(())
                }
            })
            .and_then(|()| file.sync_all())
            .and_then(|()| self.sync());
        if let Err(error) = written {
            // A partial write remains private here. Remove it only when both its
            // identity and contents still agree with the file we opened.
            if let Ok(content) = self.read_file(name, id, None)
                && bytes.starts_with(&content.bytes)
            {
                let _ = self.unlink(name, false);
            }
            return Err(error);
        }
        Ok(Stamp {
            id,
            sha256: digest(bytes),
            executable: mode & 0o111 != 0,
        })
    }

    pub fn mkdir(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<()> {
        let name = component(name)?;
        check(unsafe { libc::mkdirat(self.0.as_raw_fd(), name.as_ptr(), mode) })?;
        self.sync()
    }

    pub fn symlink_new(&self, name: &OsStr, target: &Path) -> io::Result<()> {
        let name = component(name)?;
        let target = CString::new(target.as_os_str().as_bytes()).map_err(io::Error::other)?;
        check(unsafe { libc::symlinkat(target.as_ptr(), self.0.as_raw_fd(), name.as_ptr()) })?;
        self.sync()
    }

    pub fn unlink(&self, name: &OsStr, directory: bool) -> io::Result<()> {
        let name = component(name)?;
        let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
        check(unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), flags) })?;
        self.sync()
    }

    pub fn rename_new(&self, from: &OsStr, target: &Self, to: &OsStr) -> io::Result<()> {
        self.rename_at(from, target, to, false)
    }

    pub fn exchange(&self, from: &OsStr, target: &Self, to: &OsStr) -> io::Result<()> {
        self.rename_at(from, target, to, true)
    }

    fn rename_at(&self, from: &OsStr, target: &Self, to: &OsStr, swap: bool) -> io::Result<()> {
        let (from, to) = (component(from)?, component(to)?);
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameatx_np(
                self.0.as_raw_fd(),
                from.as_ptr(),
                target.0.as_raw_fd(),
                to.as_ptr(),
                if swap {
                    libc::RENAME_SWAP
                } else {
                    libc::RENAME_EXCL
                },
            )
        };
        #[cfg(not(target_os = "macos"))]
        let result = {
            let _ = (from, to, target, swap);
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Hat file changes require macOS",
            ));
        };
        check(result)?;
        self.sync()?;
        target.sync()
    }

    pub fn require_exclusive_rename(&self) -> io::Result<()> {
        self.require_rename_support(false)
    }

    pub fn require_rename_support(&self, swap: bool) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            let mut request = libc::attrlist {
                bitmapcount: libc::ATTR_BIT_MAP_COUNT,
                reserved: 0,
                commonattr: 0,
                volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES,
                dirattr: 0,
                fileattr: 0,
                forkattr: 0,
            };
            // The buffer begins with its byte length, followed by two arrays of four u32s.
            let mut data = [0_u32; 9];
            check(unsafe {
                libc::fgetattrlist(
                    self.0.as_raw_fd(),
                    (&raw mut request).cast(),
                    data.as_mut_ptr().cast(),
                    size_of_val(&data),
                    0,
                )
            })?;
            const INTERFACES: usize = 1;
            let capability = libc::VOL_CAP_INT_RENAME_EXCL
                | if swap {
                    libc::VOL_CAP_INT_RENAME_SWAP
                } else {
                    0
                };
            if data[0] as usize == size_of_val(&data)
                && data[1 + INTERFACES] & data[5 + INTERFACES] & capability == capability
            {
                return Ok(());
            }
        }
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this volume does not support the required atomic rename operations",
        ))
    }

    pub fn empty(&self) -> io::Result<bool> {
        self.visit_names(|_| Ok(false))
    }

    pub fn names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        self.visit_names(|name| {
            names.push(name.to_str().map_err(io::Error::other)?.to_owned());
            Ok(true)
        })?;
        names.sort();
        Ok(names)
    }

    fn visit_names(&self, mut visit: impl FnMut(&CStr) -> io::Result<bool>) -> io::Result<bool> {
        // Opening "." gives the directory stream an independent read offset.
        let fd = unsafe { libc::openat(self.0.as_raw_fd(), c".".as_ptr(), DIR_FLAGS) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(error);
        }
        let result = loop {
            #[cfg(target_os = "macos")]
            let errno = unsafe { libc::__error() };
            #[cfg(not(target_os = "macos"))]
            let errno = unsafe { libc::__errno_location() };
            unsafe { *errno = 0 };
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break if unsafe { *errno } == 0 {
                    Ok(true)
                } else {
                    Err(io::Error::last_os_error())
                };
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if !matches!(name.to_bytes(), b"." | b"..") {
                match visit(name) {
                    Ok(true) => {}
                    result => break result,
                }
            }
        };
        unsafe { libc::closedir(stream) };
        result
    }

    fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }
}

const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[cfg(target_os = "macos")]
pub(super) use access_control::for_path as has_extended_acl;

#[cfg(target_os = "macos")]
mod access_control {
    use super::*;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }

    pub(in crate::core) fn for_path(path: &Path) -> io::Result<bool> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
        has_acl(unsafe { acl_get_link_np(path.as_ptr(), ACL_TYPE_EXTENDED) })
    }

    pub(super) fn for_fd(fd: libc::c_int) -> io::Result<bool> {
        has_acl(unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED) })
    }

    fn has_acl(acl: *mut libc::c_void) -> io::Result<bool> {
        if !acl.is_null() {
            unsafe { acl_free(acl) };
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            // macOS returns ENOENT for a file without an extended ACL.
            Some(libc::ENOENT | libc::ENOTSUP) => Ok(false),
            _ => Err(error),
        }
    }
}

/// Resolve in-tree links, then read through the root descriptor without following
/// any links that may have replaced components since resolution.
pub(crate) fn bounded_entry(root: &Path, path: &Path) -> io::Result<Option<Entry>> {
    let dir = Dir::open(root)?;
    let outside = || {
        io::Error::other(format!(
            "{} points outside {}",
            path.display(),
            root.display()
        ))
    };
    let mut resolved = root.to_owned();
    for part in path.strip_prefix(root).map_err(|_| outside())?.components() {
        let Component::Normal(name) = part else {
            return Err(outside());
        };
        resolved.push(name);
        match std::fs::symlink_metadata(&resolved) {
            Ok(info) if info.is_symlink() => {
                resolved = std::fs::canonicalize(&resolved)?;
                if !resolved.starts_with(root) {
                    return Err(outside());
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    let relative = resolved.strip_prefix(root).map_err(|_| outside())?;
    if relative.as_os_str().is_empty() {
        return Ok(Some(Entry::Directory));
    }
    dir.entry(relative)
}

fn component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') || matches!(bytes, b"." | b"..") {
        return Err(io::Error::other("unsafe path component"));
    }
    CString::new(bytes).map_err(io::Error::other)
}

fn owned(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // A successful open returns a descriptor owned by this caller.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
