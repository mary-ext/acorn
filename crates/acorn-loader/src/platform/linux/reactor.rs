//! interposes libc's `epoll_wait` and registers a private `eventfd` ([`WAKE`]) on Phoenix's network epoll instance so
//! waking [`WAKE`] drives acorn's tasks inside Phoenix's tokio runtime.

use std::cell::Cell;
use std::ffi::c_int;
use std::panic;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use libc::epoll_event;

use crate::{log, rest};

// epoll fd shared by Phoenix's network threads, or -1 until discovered
static NETWORK: AtomicI32 = AtomicI32::new(-1);
static WAKE: OnceLock<c_int> = OnceLock::new();

thread_local! {
	static LAST_EPOLL: Cell<c_int> = const { Cell::new(-1) };
	static SENDS: Cell<bool> = const { Cell::new(false) };
}

/// epoll user-data token for [`WAKE`]; its static address cannot collide with Phoenix's own tokens.
fn token() -> u64 {
	(&raw const WAKE) as u64
}

/// marks the current thread as a Phoenix network thread and attaches [`WAKE`] to its epoll instance.
pub fn enter_network_thread() {
	SENDS.set(true);
	let epoll = LAST_EPOLL.get();
	if epoll != -1 {
		attach(epoll);
	}
}

fn attach(epoll: c_int) {
	if NETWORK.load(Ordering::Acquire) != -1 {
		return;
	}
	// SAFETY: no requirements
	let wake = *WAKE.get_or_init(|| unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) });
	if NETWORK
		.compare_exchange(-1, epoll, Ordering::AcqRel, Ordering::Acquire)
		.is_err()
	{
		return;
	}
	let mut event = epoll_event {
		events: libc::EPOLLIN as u32,
		u64: token(),
	};
	// SAFETY: both are open, and `epoll_wait` below keeps the event from Phoenix
	if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, wake, &raw mut event) } != 0 {
		rest::give_up("can't wake its network threads");
	}
	wake_network_thread();
}

/// wakes a parked network thread to poll pending tasks.
pub fn wake_network_thread() {
	if let Some(wake) = WAKE.get() {
		let one = 1u64;
		// SAFETY: `eventfd` takes an 8-byte counter increment
		unsafe { libc::write(*wake, (&raw const one).cast(), 8) };
	}
}

// interposes libc's `epoll_wait` to steal [`WAKE`] events and poll acorn's tasks
#[unsafe(no_mangle)]
unsafe extern "C" fn epoll_wait(epoll: c_int, events: *mut epoll_event, most: c_int, timeout: c_int) -> c_int {
	type EpollWait = unsafe extern "C" fn(c_int, *mut epoll_event, c_int, c_int) -> c_int;
	static REAL: AtomicUsize = AtomicUsize::new(0);

	let real = super::next_symbol(c"epoll_wait", &REAL).expect("libc has no epoll_wait");
	// SAFETY: it's libc's `epoll_wait`
	let real = unsafe { std::mem::transmute::<usize, EpollWait>(real) };

	crate::now_running();
	LAST_EPOLL.set(epoll);
	if SENDS.get() {
		attach(epoll);
	}
	// SAFETY: passes on the caller's arguments
	let count = unsafe { real(epoll, events, most, timeout) };
	if count <= 0 || NETWORK.load(Ordering::Acquire) != epoll {
		return count;
	}

	// SAFETY: the kernel just filled in this many
	let events = unsafe { std::slice::from_raw_parts_mut(events, count as usize) };
	let Some(own) = events.iter().position(|event| event.u64 == token()) else {
		return count;
	};
	events.copy_within(own + 1.., own);
	if let Some(wake) = WAKE.get() {
		let mut times = 0u64;
		// SAFETY: it's an eventfd, which gives 8 bytes
		unsafe { libc::read(*wake, (&raw mut times).cast(), 8) };
	}
	if panic::catch_unwind(rest::poll_tasks).is_err() {
		log!("sending requests panicked");
	}
	count - 1
}
