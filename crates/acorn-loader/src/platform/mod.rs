//! OS-specific loader primitives: library entry point, address space inspection, memory protection, reactor wakeup,
//! and socket peer authentication.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported;

#[cfg(unix)]
use std::env;
#[cfg(unix)]
use std::ffi::{OsStr, OsString, c_int, c_void};
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use anyhow::{Result, ensure};

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use unsupported::*;

/// splits a preload env var into its non-empty library paths.
#[cfg(unix)]
pub(crate) fn preload_entries(value: &[u8], split: fn(u8) -> bool) -> impl Iterator<Item = &[u8]> {
	value.split(move |&byte| split(byte)).filter(|path| !path.is_empty())
}

/// returns whether a preload entry refers to acorn's shared library.
#[cfg(unix)]
pub(crate) fn is_acorn_library(path: &[u8]) -> bool {
	Path::new(OsStr::from_bytes(path)).file_name() == Some(OsStr::new(acorn_platform::LIBRARY_NAME))
}

/// removes acorn's shared library from `var` so child processes don't inherit it, returning its previous value.
///
/// # Safety
///
/// must be called while no other thread is running.
#[cfg(unix)]
pub(crate) unsafe fn leave_preload(var: &str, split: fn(u8) -> bool) -> Option<OsString> {
	let preload = env::var_os(var)?;
	let kept: Vec<_> = preload_entries(preload.as_bytes(), split)
		.filter(|path| !is_acorn_library(path))
		.collect();
	// SAFETY: passed on to the caller
	unsafe {
		if kept.is_empty() {
			env::remove_var(var);
		} else {
			env::set_var(var, OsString::from_vec(kept.join(&b':')));
		}
	}
	Some(preload)
}

/// makes the read-only data pages covering `addrs` temporarily writable while running `write`, then restores
/// `PROT_READ`.
///
/// # Safety
///
/// caller must serialize concurrent page protection changes and ensure every address in `addrs` lies in readable
/// relocated read-only data.
#[cfg(unix)]
pub unsafe fn with_writable(addrs: &[usize], write: impl FnOnce()) -> Result<()> {
	// SAFETY: sysconf only reads
	let page_size = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?;
	ensure!(!addrs.is_empty(), "nothing to change");

	let mut pages: Vec<usize> = addrs
		.iter()
		.flat_map(|&addr| {
			let first = addr / page_size * page_size;
			let last = (addr + size_of::<usize>() - 1) / page_size * page_size;
			[first, last]
		})
		.collect();
	pages.sort_unstable();
	pages.dedup();

	let protect = |page: usize, protection: c_int| {
		// SAFETY: caller vouches that the page is mapped read-only data
		let status = unsafe { libc::mprotect(page as *mut c_void, page_size, protection) };
		ensure!(
			status == 0,
			"can't change memory protection: {}",
			io::Error::last_os_error()
		);
		Ok(())
	};

	for (done, &page) in pages.iter().enumerate() {
		if let Err(error) = protect(page, libc::PROT_READ | libc::PROT_WRITE) {
			for &page in &pages[..done] {
				let _ = protect(page, libc::PROT_READ);
			}
			return Err(error);
		}
	}
	write();
	let mut restore_error = None;
	for &page in &pages {
		if let Err(error) = protect(page, libc::PROT_READ)
			&& restore_error.is_none()
		{
			restore_error = Some(error);
		}
	}
	restore_error.map_or(Ok(()), Err)
}
