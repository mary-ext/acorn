mod memory;
mod reactor;
mod relaunch;

use std::ffi::CStr;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use memory::{MALLOC_SLACK, image_base, is_code, is_executable, is_image, is_own_stack, malloc_size, read_memory};
pub use reactor::{enter_network_thread, wake_network_thread};

#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = crate::init;

const PRELOAD_VAR: &str = "LD_PRELOAD";

fn is_preload_separator(byte: u8) -> bool {
	matches!(byte, b':' | b' ')
}

/// resolves the next `name` in the load order via `dlsym(RTLD_NEXT)` and caches its address in `cache`.
fn next_symbol(name: &CStr, cache: &AtomicUsize) -> Option<usize> {
	let mut next = cache.load(Ordering::Relaxed);
	if next == 0 {
		// SAFETY: a C string
		next = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) } as usize;
		if next == 0 {
			return None;
		}
		cache.store(next, Ordering::Relaxed);
	}
	Some(next)
}

/// claims this process if it is a main `discord-phoenix` instance (not a restart waiter), strips acorn from
/// `LD_PRELOAD`, and returns the executable path.
///
/// # Safety
///
/// must be called during library initialization while no other thread is running.
pub unsafe fn claim_process() -> Option<PathBuf> {
	let exe = std::fs::read_link("/proc/self/exe").ok()?;
	if !acorn_platform::is_phoenix_exe(&exe) {
		return None;
	}
	// SAFETY: passed on to the caller
	if unsafe { relaunch::take_waiter() } {
		return None;
	}
	// SAFETY: passed on to the caller
	let original = unsafe { super::leave_preload(PRELOAD_VAR, is_preload_separator) };
	relaunch::remember(original);
	Some(exe)
}

/// returns whether the connecting Unix socket peer belongs to the current user.
pub fn is_own_user(stream: &UnixStream) -> bool {
	let mut credentials = libc::ucred { pid: 0, uid: 0, gid: 0 };
	let mut len = size_of::<libc::ucred>() as libc::socklen_t;
	// SAFETY: `credentials` is as long as `len` says
	let status = unsafe {
		libc::getsockopt(
			stream.as_raw_fd(),
			libc::SOL_SOCKET,
			libc::SO_PEERCRED,
			(&raw mut credentials).cast(),
			&raw mut len,
		)
	};
	status == 0 && credentials.uid == acorn_platform::current_uid()
}
