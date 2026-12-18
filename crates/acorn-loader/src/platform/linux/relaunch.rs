//! preserves acorn across Phoenix self-restarts on Linux.
//!
//! `claim_process` strips `libacorn.so` from `LD_PRELOAD` so arbitrary child processes don't inherit it. to keep
//! acorn loaded after a restart, we interpose `posix_spawn` and `posix_spawnp` and restore `LD_PRELOAD` when Phoenix
//! spawns a restart waiter (either `DISCORD_LAUNCHER_PATH` or `discord-phoenix` passed our PID).

use std::env;
use std::ffi::{CStr, OsStr, OsString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;

use super::{PRELOAD_VAR, is_preload_separator, next_symbol};
use crate::log;
use crate::platform::{is_acorn_library, preload_entries};

const PRELOAD_PREFIX: &[u8] = b"LD_PRELOAD=";
/// set on a `discord-phoenix` waiter so `claim_process` skips it and leaves `LD_PRELOAD` for the next Phoenix.
const WAITER: &str = "ACORN_WAITER";
const WAITER_PREFIX: &[u8] = b"ACORN_WAITER=";
const WAITER_ENTRY: &CStr = c"ACORN_WAITER=1";

struct Preload {
	/// `LD_PRELOAD` before acorn stripped itself
	original: OsString,
	/// `LD_PRELOAD` after acorn stripped itself
	kept: Option<OsString>,
	/// acorn's entry in [`Self::original`]
	ours: Vec<u8>,
	/// `$DISCORD_LAUNCHER_PATH`, if set and non-empty
	launcher: Option<OsString>,
}

static PRELOAD: OnceLock<Preload> = OnceLock::new();

impl Preload {
	fn new(original: OsString, kept: Option<OsString>, launcher: Option<OsString>) -> Option<Self> {
		let ours = entries(original.as_bytes())
			.find(|entry| is_acorn_library(entry))?
			.to_vec();
		Some(Self {
			original,
			kept,
			ours,
			launcher: launcher.filter(|value| !value.is_empty()),
		})
	}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Relaunch {
	/// `$DISCORD_LAUNCHER_PATH`; not `discord-phoenix`, so `claim_process` skips it without `ACORN_WAITER`
	Launcher,
	/// a `discord-phoenix` waiter; needs `ACORN_WAITER=1` so `claim_process` leaves `LD_PRELOAD` for the next Phoenix
	Waiter,
}

/// records `LD_PRELOAD` as this process received it so restarts can restore it. call right after `leave_preload`.
pub fn remember(original: Option<OsString>) {
	let preload = original
		.and_then(|original| Preload::new(original, env::var_os(PRELOAD_VAR), env::var_os("DISCORD_LAUNCHER_PATH")));
	if let Some(preload) = preload {
		let _ = PRELOAD.set(preload);
	}
}

/// returns whether this process is a restart waiter, clearing [`WAITER`] so the next Phoenix claims normally.
///
/// # Safety
///
/// must be called while no other thread is running.
pub unsafe fn take_waiter() -> bool {
	let waiter = env::var_os(WAITER).is_some();
	if waiter {
		// SAFETY: passed on to the caller
		unsafe { env::remove_var(WAITER) };
	}
	waiter
}

fn entries(preload: &[u8]) -> impl Iterator<Item = &[u8]> {
	preload_entries(preload, is_preload_separator)
}

/// identifies a restart child: `$DISCORD_LAUNCHER_PATH`, or `discord-phoenix` (or `/proc/self/exe`) passed our PID.
/// Phoenix spawns itself for non-restart helpers like `--gst-vulkan-probe` and passes small numbers to unrelated
/// tools like `--node 128`, so matching both executable and PID is required.
///
/// # Safety
///
/// `file` is a C string, and `argv` is a null-terminated array of C strings.
unsafe fn relaunch_kind(preload: &Preload, file: *const c_char, argv: *const *const c_char) -> Option<Relaunch> {
	// SAFETY: passed on to the caller
	let file = unsafe { CStr::from_ptr(file) }.to_bytes();
	let is_phoenix = file == b"/proc/self/exe" || acorn_platform::is_phoenix_exe(Path::new(OsStr::from_bytes(file)));
	if preload
		.launcher
		.as_ref()
		.is_some_and(|launcher| launcher.as_bytes() == file)
	{
		return Some(if is_phoenix {
			Relaunch::Waiter
		} else {
			Relaunch::Launcher
		});
	}
	if !is_phoenix {
		return None;
	}
	let pid = std::process::id().to_string();
	// SAFETY: passed on to the caller
	unsafe { strings(argv) }
		.skip(1)
		.any(|arg| arg == pid.as_bytes())
		.then_some(Relaunch::Waiter)
}

/// # Safety
///
/// `list` is a null-terminated array of C strings.
unsafe fn strings<'a>(list: *const *const c_char) -> impl Iterator<Item = &'a [u8]> {
	(0..)
		// SAFETY: stops at the terminating null, per the caller
		.map(move |i| unsafe { *list.add(i) })
		.take_while(|entry| !entry.is_null())
		// SAFETY: a C string, per the caller
		.map(|entry| unsafe { CStr::from_ptr(entry) }.to_bytes())
}

/// computes the child's `LD_PRELOAD`: leaves it alone if acorn is already present, restores the original value
/// (preserving other mods' order) if unchanged since init, or prepends acorn otherwise.
fn restore(preload: &Preload, value: Option<&[u8]>) -> Vec<u8> {
	match value {
		Some(value) if entries(value).any(is_acorn_library) => value.to_vec(),
		_ if value == preload.kept.as_ref().map(|kept| kept.as_bytes()) => preload.original.as_bytes().to_vec(),
		Some(value) if !value.is_empty() => [&preload.ours, &b":"[..], value].concat(),
		_ => preload.ours.clone(),
	}
}

/// builds the replacement NUL-terminated `LD_PRELOAD=...` entry and the remaining `envp` pointers (excluding any
/// existing `LD_PRELOAD` or `ACORN_WAITER` entries).
///
/// # Safety
///
/// `envp` is a null-terminated array of C strings that outlives the returned pointers.
unsafe fn child_env(preload: &Preload, envp: *const *const c_char) -> (Vec<u8>, Vec<*const c_char>) {
	let mut existing = None;
	let mut ptrs = Vec::new();
	for i in 0.. {
		// SAFETY: stops at the terminating null, per the caller
		let ptr = unsafe { *envp.add(i) };
		if ptr.is_null() {
			break;
		}
		// SAFETY: a C string, per the caller
		let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
		if let Some(value) = bytes.strip_prefix(PRELOAD_PREFIX) {
			if existing.is_none() {
				existing = Some(value);
			}
		} else if !bytes.starts_with(WAITER_PREFIX) {
			ptrs.push(ptr);
		}
	}
	let restored = restore(preload, existing);
	let mut entry = Vec::with_capacity(PRELOAD_PREFIX.len() + restored.len() + 1);
	entry.extend_from_slice(PRELOAD_PREFIX);
	entry.extend_from_slice(&restored);
	entry.push(0);
	(entry, ptrs)
}

type Spawn = unsafe extern "C" fn(
	*mut libc::pid_t,
	*const c_char,
	*const c_void,
	*const c_void,
	*const *const c_char,
	*const *const c_char,
) -> c_int;

struct SpawnArgs {
	pid: *mut libc::pid_t,
	file: *const c_char,
	actions: *const c_void,
	attrs: *const c_void,
	argv: *const *const c_char,
	envp: *const *const c_char,
}

/// resolves `name` via `dlsym(RTLD_NEXT)` and calls it, restoring `LD_PRELOAD` for restart waiters.
///
/// # Safety
///
/// `name` must be `posix_spawn` or `posix_spawnp`, and `args` must be valid arguments for it.
unsafe fn spawn(name: &CStr, cache: &AtomicUsize, args: SpawnArgs) -> c_int {
	let Some(next) = next_symbol(name, cache) else {
		return libc::ENOSYS;
	};
	// SAFETY: `name` is `posix_spawn` or `posix_spawnp`
	let next = unsafe { std::mem::transmute::<usize, Spawn>(next) };

	let target = PRELOAD.get().and_then(|preload| {
		if args.file.is_null() || args.argv.is_null() || args.envp.is_null() {
			return None;
		}
		// SAFETY: `posix_spawn` arguments, per the caller
		Some((preload, unsafe { relaunch_kind(preload, args.file, args.argv) }?))
	});
	let Some((preload, kind)) = target else {
		// SAFETY: passed on to the caller
		return unsafe { next(args.pid, args.file, args.actions, args.attrs, args.argv, args.envp) };
	};

	// SAFETY: passed on to the caller
	let (preload_entry, mut ptrs) = unsafe { child_env(preload, args.envp) };
	ptrs.push(preload_entry.as_ptr().cast());
	if kind == Relaunch::Waiter {
		ptrs.push(WAITER_ENTRY.as_ptr());
	}
	ptrs.push(std::ptr::null());
	// SAFETY: `args.file` is a C string, per the caller
	log!(
		"preserving acorn across restart via {}",
		unsafe { CStr::from_ptr(args.file) }.to_string_lossy()
	);
	// SAFETY: passed on to the caller; `preload_entry`, `WAITER_ENTRY`, and `args.envp`'s strings outlive `next`
	unsafe { next(args.pid, args.file, args.actions, args.attrs, args.argv, ptrs.as_ptr()) }
}

// interposes libc's `posix_spawn`; see the module documentation
#[unsafe(no_mangle)]
unsafe extern "C" fn posix_spawn(
	pid: *mut libc::pid_t,
	path: *const c_char,
	actions: *const c_void,
	attrs: *const c_void,
	argv: *const *const c_char,
	envp: *const *const c_char,
) -> c_int {
	static REAL: AtomicUsize = AtomicUsize::new(0);
	let args = SpawnArgs {
		pid,
		file: path,
		actions,
		attrs,
		argv,
		envp,
	};
	// SAFETY: forwarding the caller's `posix_spawn` arguments
	unsafe { spawn(c"posix_spawn", &REAL, args) }
}

// interposes libc's `posix_spawnp` (used by Rust's `Command`); see the module documentation
#[unsafe(no_mangle)]
unsafe extern "C" fn posix_spawnp(
	pid: *mut libc::pid_t,
	file: *const c_char,
	actions: *const c_void,
	attrs: *const c_void,
	argv: *const *const c_char,
	envp: *const *const c_char,
) -> c_int {
	static REAL: AtomicUsize = AtomicUsize::new(0);
	let args = SpawnArgs {
		pid,
		file,
		actions,
		attrs,
		argv,
		envp,
	};
	// SAFETY: forwarding the caller's `posix_spawnp` arguments
	unsafe { spawn(c"posix_spawnp", &REAL, args) }
}

#[cfg(test)]
mod tests {
	use super::*;

	fn preload(original: &str, kept: Option<&str>) -> Preload {
		Preload::new(original.into(), kept.map(Into::into), None).unwrap()
	}

	#[test]
	fn restores_what_acorn_left() {
		let preload = preload("/a.so /x/libacorn.so:/b.so", Some("/a.so:/b.so"));
		assert_eq!(restore(&preload, Some(b"/a.so:/b.so")), b"/a.so /x/libacorn.so:/b.so");
	}

	#[test]
	fn restores_acorn_alone() {
		let preload = preload("/x/libacorn.so", None);
		assert_eq!(restore(&preload, None), b"/x/libacorn.so");
		assert_eq!(restore(&preload, Some(b"")), b"/x/libacorn.so");
	}

	#[test]
	fn puts_acorn_in_front_of_what_changed() {
		let preload = preload("/x/libacorn.so:/a.so", Some("/a.so"));
		assert_eq!(restore(&preload, Some(b"/c.so")), b"/x/libacorn.so:/c.so");
		assert_eq!(
			restore(&preload, Some(b"/c.so:/y/libacorn.so")),
			b"/c.so:/y/libacorn.so"
		);
	}

	#[test]
	fn replaces_preload_and_strips_waiter() {
		let preload = preload("/x/libacorn.so", None);
		let entries = [c"HOME=/home/a", c"ACORN_WAITER=1", c"LD_PRELOAD=/a.so"];
		let mut envp: Vec<*const c_char> = entries.iter().map(|entry| entry.as_ptr()).collect();
		envp.push(std::ptr::null());
		// SAFETY: a null-terminated array of C strings
		let (preload_entry, ptrs) = unsafe { child_env(&preload, envp.as_ptr()) };
		assert_eq!(preload_entry, b"LD_PRELOAD=/x/libacorn.so:/a.so\0");
		let kept: Vec<&[u8]> = ptrs
			.iter()
			// SAFETY: pointers come from `entries`
			.map(|&ptr| unsafe { CStr::from_ptr(ptr) }.to_bytes())
			.collect();
		assert_eq!(kept, [b"HOME=/home/a"]);
	}

	#[test]
	fn classifies_waiters_and_probes() {
		let preload = preload("/x/libacorn.so", None);
		let pid = std::ffi::CString::new(std::process::id().to_string()).unwrap();
		let phoenix = c"/p/phoenix-2/bin/discord-phoenix";
		let waiter = [phoenix.as_ptr(), c"--wait".as_ptr(), pid.as_ptr(), std::ptr::null()];
		let self_waiter = [c"/proc/self/exe".as_ptr(), pid.as_ptr(), std::ptr::null()];
		let probe = [
			c"/proc/self/exe".as_ptr(),
			c"--gst-vulkan-probe".as_ptr(),
			std::ptr::null(),
		];
		let other = [c"video-codec-probe".as_ptr(), pid.as_ptr(), std::ptr::null()];
		// SAFETY: C strings and null-terminated arrays of them
		unsafe {
			assert_eq!(
				relaunch_kind(&preload, phoenix.as_ptr(), waiter.as_ptr()),
				Some(Relaunch::Waiter)
			);
			assert_eq!(
				relaunch_kind(&preload, c"/proc/self/exe".as_ptr(), self_waiter.as_ptr()),
				Some(Relaunch::Waiter)
			);
			assert_eq!(
				relaunch_kind(&preload, c"/proc/self/exe".as_ptr(), probe.as_ptr()),
				None
			);
			assert_eq!(
				relaunch_kind(&preload, c"/p/lib/video-codec-probe".as_ptr(), other.as_ptr()),
				None
			);
		}
	}

	#[test]
	fn classifies_launcher_and_ignores_empty_launcher() {
		let preload = Preload::new("/x/libacorn.so".into(), None, Some("/opt/discord/discord".into())).unwrap();
		let argv = [c"/opt/discord/discord".as_ptr(), std::ptr::null()];
		// SAFETY: C strings and a null-terminated array of them
		assert_eq!(
			unsafe { relaunch_kind(&preload, c"/opt/discord/discord".as_ptr(), argv.as_ptr()) },
			Some(Relaunch::Launcher)
		);

		let empty_launcher = Preload::new("/x/libacorn.so".into(), None, Some("".into())).unwrap();
		let empty_argv = [c"".as_ptr(), std::ptr::null()];
		// SAFETY: C strings and a null-terminated array of them
		assert_eq!(
			unsafe { relaunch_kind(&empty_launcher, c"".as_ptr(), empty_argv.as_ptr()) },
			None
		);
	}
}
