// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! What a native crash leaves behind: one line in the log saying what it
//! was and where.
//!
//! A panic has a hook (see `logs::catch_panics`), but a crash is not a
//! panic. An access violation in a DLL, an instruction the CPU does not
//! have, a segmentation fault in a driver: each ended the program with a
//! status code and nothing else, and the report that came back was "it
//! closes" (#313, #318, #326). The handlers here write one line before the
//! crash goes on to wherever it was going:
//!
//! ```text
//! FATAL [concat-worker-1] crash: SIGSEGV (bad memory access) at 0x10 in libonnxruntime.so.1.28.0+0x1a2b3c
//! FATAL [main] crash: 0xC0000005 EXCEPTION_ACCESS_VIOLATION, reading 0x10, in onnxruntime.dll+0x1a2b3c
//! ```
//!
//! The module and the offset into it are what a shipped build can say: it
//! is stripped, so there are no function names to give, but the offset
//! against the same release's library is an exact place. The line goes to
//! standard error and to this run's log file.
//!
//! Nothing is handled. After the line is written the crash carries on as
//! it would have: on Windows the previous filter and Windows Error
//! Reporting see it, and on Unix the previous handler (Rust's own, which
//! names a stack overflow) is put back and the fault happens again under
//! it, so the process dies of the same signal with the same core dump.
//!
//! A crash handler runs in a broken process, so this one allocates
//! nothing and takes no lock: the line is formatted into a buffer on the
//! stack and written with one system call per destination, to a file
//! handle duplicated for it when the log opened.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by the first crash, so a crash inside the handler, or on a second
/// thread at the same moment, does not write over the first one's line.
static CRASHING: AtomicBool = AtomicBool::new(false);

static INSTALL: Once = Once::new();

/// Installs the handlers. Call as early as a run can - before anything
/// loads a library that might crash. Safe to call more than once.
pub fn catch() {
    INSTALL.call_once(|| {
        // SAFETY: called once, before any crash can reach the handlers,
        // which only read what is set here.
        unsafe { platform::install() }
    });
}

/// Gives the handlers this run's log file to write to as well as standard
/// error. The file is duplicated and the duplicate kept open for the rest
/// of the run, so the handlers never touch the logger's own copy, or its
/// lock.
pub(crate) fn write_to(file: &std::fs::File) {
    if let Ok(file) = file.try_clone() {
        platform::keep(file);
    }
}

/// One line, built on the stack. Formatting into it allocates nothing;
/// what does not fit is cut off.
struct Line {
    buf: [u8; 1024],
    len: usize,
}

impl Line {
    const fn new() -> Self {
        Self {
            buf: [0; 1024],
            len: 0,
        }
    }

    fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl std::fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let room = self.buf.len() - self.len;
        let n = text.len().min(room);
        self.buf[self.len..self.len + n].copy_from_slice(&text.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// The last component of a path, for a module's name: the folder it was
/// loaded from is the install folder, which says nothing.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(unix)]
mod platform {
    use super::{CRASHING, Line, Ordering, file_name};
    use std::cell::UnsafeCell;
    use std::ffi::{CStr, c_int, c_void};
    use std::fmt::Write as _;
    use std::mem::MaybeUninit;
    use std::os::fd::IntoRawFd;
    use std::sync::atomic::AtomicI32;

    /// The log file's duplicate, or -1 before the log opens.
    static FILE: AtomicI32 = AtomicI32::new(-1);

    /// The signals a crash arrives as, and what each one means.
    const SIGNALS: [(c_int, &str, &str); 5] = [
        (libc::SIGSEGV, "SIGSEGV", "bad memory access"),
        (libc::SIGBUS, "SIGBUS", "bad memory access"),
        (
            libc::SIGILL,
            "SIGILL",
            "an instruction this CPU does not have",
        ),
        (libc::SIGFPE, "SIGFPE", "an arithmetic fault"),
        (libc::SIGABRT, "SIGABRT", "aborted"),
    ];

    /// The handler each signal had before this one, put back when it fires.
    struct Previous(UnsafeCell<[MaybeUninit<libc::sigaction>; SIGNALS.len()]>);
    // SAFETY: written once by `install` before any handler is registered,
    // then only read.
    unsafe impl Sync for Previous {}
    static PREVIOUS: Previous = Previous(UnsafeCell::new(
        [const { MaybeUninit::uninit() }; SIGNALS.len()],
    ));

    pub(super) fn keep(file: std::fs::File) {
        let fd = file.into_raw_fd();
        let old = FILE.swap(fd, Ordering::SeqCst);
        if old >= 0 {
            // SAFETY: `old` was a descriptor this module owned.
            unsafe { libc::close(old) };
        }
    }

    pub(super) unsafe fn install() {
        let previous = PREVIOUS.0.get();
        for (index, (signal, _, _)) in SIGNALS.iter().enumerate() {
            // SAFETY: plain sigaction calls on a zeroed struct; PREVIOUS
            // is written before the handler that reads it is installed.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal
                    as extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void)
                    as libc::sighandler_t;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut action.sa_mask);
                let slot = (*previous)[index].as_mut_ptr();
                if libc::sigaction(*signal, std::ptr::null(), slot) != 0 {
                    continue;
                }
                libc::sigaction(*signal, &action, std::ptr::null_mut());
            }
        }
    }

    extern "C" fn on_signal(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
        let Some(index) = SIGNALS.iter().position(|(s, _, _)| *s == signal) else {
            return;
        };
        if !CRASHING.swap(true, Ordering::SeqCst) {
            // SAFETY: the kernel hands a valid siginfo and context to an
            // SA_SIGINFO handler.
            let line = unsafe { describe(index, info, context) };
            write(&line);
        }
        // SAFETY: the slot was filled by `install`. Putting the old handler
        // back and returning makes a fault happen again under it.
        unsafe {
            let previous = (*PREVIOUS.0.get())[index].as_ptr();
            libc::sigaction(signal, previous, std::ptr::null_mut());
            // Sent by another process (kill) or by raise(): returning would
            // not happen again, so send it again.
            if (*info).si_code <= 0 {
                libc::raise(signal);
            }
        }
    }

    unsafe fn describe(index: usize, info: *mut libc::siginfo_t, context: *mut c_void) -> Line {
        let (_, name, meaning) = SIGNALS[index];
        let mut line = Line::new();
        let _ = write!(line, "FATAL [");
        thread_name(&mut line);
        let _ = write!(line, "] crash: {name} ({meaning})");
        // SAFETY: as `on_signal` says.
        let address = unsafe { fault_address(info) };
        if matches!(name, "SIGSEGV" | "SIGBUS") {
            let _ = write!(line, " at {address:#x}");
        }
        // SAFETY: as `on_signal` says.
        match unsafe { program_counter(context) } {
            Some(pc) => where_(&mut line, pc),
            None => where_(&mut line, address),
        }
        let _ = writeln!(line);
        line
    }

    /// ` in libfoo.so+0x1234`, or the bare address when no module has it.
    fn where_(line: &mut Line, pc: usize) {
        if pc == 0 {
            return;
        }
        // SAFETY: dladdr only reads the loader's tables; the strings it
        // returns live as long as the module.
        unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(pc as *const c_void, &mut info) != 0 && !info.dli_fname.is_null() {
                let path = CStr::from_ptr(info.dli_fname).to_string_lossy();
                let offset = pc.wrapping_sub(info.dli_fbase as usize);
                let _ = write!(line, " in {}+{offset:#x}", file_name(&path));
                return;
            }
        }
        let _ = write!(line, " at pc {pc:#x}");
    }

    unsafe fn fault_address(info: *mut libc::siginfo_t) -> usize {
        // SAFETY: as `on_signal` says.
        unsafe {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                (*info).si_addr() as usize
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            {
                (*info).si_addr as usize
            }
        }
    }

    /// Where the faulting instruction is, on the targets Concat ships to.
    #[allow(unused_variables)]
    unsafe fn program_counter(context: *mut c_void) -> Option<usize> {
        if context.is_null() {
            return None;
        }
        // SAFETY: an SA_SIGINFO handler's third argument is a ucontext_t.
        unsafe {
            let context = context as *const libc::ucontext_t;
            #[cfg(all(
                any(target_os = "linux", target_os = "android"),
                target_arch = "x86_64"
            ))]
            return Some((*context).uc_mcontext.gregs[libc::REG_RIP as usize] as usize);
            #[cfg(all(
                any(target_os = "linux", target_os = "android"),
                target_arch = "aarch64"
            ))]
            return Some((*context).uc_mcontext.pc as usize);
            #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
            return (*context)
                .uc_mcontext
                .as_ref()
                .map(|m| m.__ss.__pc as usize);
            #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
            return (*context)
                .uc_mcontext
                .as_ref()
                .map(|m| m.__ss.__rip as usize);
            #[allow(unreachable_code)]
            None
        }
    }

    /// The thread's name as the kernel has it - what Rust gave the threads
    /// it started, cut to 15 bytes on Linux - or its id.
    fn thread_name(line: &mut Line) {
        let mut name = [0u8; 64];
        // SAFETY: each call writes at most the buffer's length, NUL
        // included.
        let named = unsafe {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr()) == 0
            }
            #[cfg(target_vendor = "apple")]
            {
                libc::pthread_getname_np(libc::pthread_self(), name.as_mut_ptr().cast(), name.len())
                    == 0
            }
            #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
            {
                false
            }
        };
        let name = CStr::from_bytes_until_nul(&name)
            .ok()
            .and_then(|name| name.to_str().ok())
            .filter(|name| named && !name.is_empty());
        match name {
            Some(name) => {
                let _ = write!(line, "{name}");
            }
            None => {
                let _ = write!(line, "?");
            }
        }
    }

    fn write(line: &Line) {
        let bytes = line.bytes();
        // SAFETY: write(2) on descriptors this process holds; a failed
        // write is ignored, there being nowhere left to say so.
        unsafe {
            libc::write(libc::STDERR_FILENO, bytes.as_ptr().cast(), bytes.len());
            let fd = FILE.load(Ordering::SeqCst);
            if fd >= 0 {
                libc::write(fd, bytes.as_ptr().cast(), bytes.len());
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{CRASHING, Line, Ordering, file_name};
    use std::fmt::Write as _;
    use std::os::windows::io::IntoRawHandle;
    use std::sync::atomic::{AtomicBool, AtomicPtr};
    use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
    use windows_sys::Win32::Storage::FileSystem::WriteFile;
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER,
        SetUnhandledExceptionFilter,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    /// The log file's duplicate, or null before the log opens.
    static FILE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

    /// The filter that was there before, which is called after this one.
    static mut PREVIOUS: LPTOP_LEVEL_EXCEPTION_FILTER = None;

    /// Guards the first-chance observer against faulting while it writes.
    /// It is separate from [`CRASHING`]: observing a fault does not mean the
    /// process is ending, and a later unhandled exception must still report.
    static OBSERVING: AtomicBool = AtomicBool::new(false);

    /// What the codes a crash arrives as mean.
    const CODES: [(u32, &str); 9] = [
        (0xC000_0005, "EXCEPTION_ACCESS_VIOLATION"),
        (0xC000_0006, "EXCEPTION_IN_PAGE_ERROR"),
        (
            0xC000_001D,
            "EXCEPTION_ILLEGAL_INSTRUCTION: an instruction this CPU does not have",
        ),
        (0xC000_0094, "EXCEPTION_INT_DIVIDE_BY_ZERO"),
        (0xC000_0096, "EXCEPTION_PRIV_INSTRUCTION"),
        (0xC000_00FD, "EXCEPTION_STACK_OVERFLOW"),
        (0xC000_0409, "STATUS_STACK_BUFFER_OVERRUN"),
        (0xC000_0374, "STATUS_HEAP_CORRUPTION"),
        (0xE06D_7363, "an uncaught C++ exception"),
    ];

    pub(super) fn keep(file: std::fs::File) {
        let handle = file.into_raw_handle();
        let old = FILE.swap(handle, Ordering::SeqCst);
        if !old.is_null() {
            // SAFETY: `old` was a handle this module owned.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(old) };
        }
    }

    pub(super) unsafe fn install() {
        // SAFETY: PREVIOUS is written here, once, before the filter that
        // reads it can run.
        unsafe { PREVIOUS = SetUnhandledExceptionFilter(Some(on_exception)) };
        // Some Windows setups terminate a faulting process without ever
        // calling the unhandled-exception filter. A first-chance handler is
        // called there too, but a fault seen first chance may still be
        // handled by a library or the system: it is only an observation,
        // never a confirmed FATAL. The unhandled filter above remains the
        // one place a crash is confirmed and reported.
        // SAFETY: the handler lives for the whole program; first = 1 puts it
        // at the front, ahead of any handler a library installs.
        unsafe { AddVectoredExceptionHandler(1, Some(on_fatal_first_chance)) };
    }

    /// The hardware fault codes worth observing first chance. A C++ or Rust
    /// panic (0xE06D7363) is raised and caught inside the process, so seeing
    /// it first chance is normal and stays quiet.
    fn is_fatal_first_chance(code: u32) -> bool {
        matches!(
            code,
            0xC000_0005
                | 0xC000_0006
                | 0xC000_001D
                | 0xC000_0094
                | 0xC000_0096
                | 0xC000_00FD
                | 0xC000_0374
                | 0xC000_0409
        )
    }

    /// Records a first-chance observation under a heading that is not
    /// `FATAL`: the exception may yet be recovered. It does not claim the
    /// crash latch and keeps no candidate that could be mistaken for a later
    /// termination.
    unsafe extern "system" fn on_fatal_first_chance(pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows hands the filter a valid record.
        let code = unsafe { (*pointers).ExceptionRecord.as_ref() }
            .map(|record| record.ExceptionCode as u32)
            .unwrap_or(0);
        if is_fatal_first_chance(code) && !OBSERVING.swap(true, Ordering::SeqCst) {
            // SAFETY: Windows hands the filter a valid record.
            let line = unsafe { describe_as(pointers, false) };
            write(&line);
            OBSERVING.store(false, Ordering::SeqCst);
        }
        // EXCEPTION_CONTINUE_SEARCH: the fault carries on to its end.
        0
    }

    /// The unhandled-exception filter: here an exception has made it out of
    /// every handler, so it is confirmed as the crash that ends the process.
    unsafe extern "system" fn on_exception(pointers: *const EXCEPTION_POINTERS) -> i32 {
        if !CRASHING.swap(true, Ordering::SeqCst) {
            // SAFETY: Windows hands the filter a valid record.
            let line = unsafe { describe_as(pointers, true) };
            write(&line);
        }
        // SAFETY: as `install` says.
        match unsafe { PREVIOUS } {
            // SAFETY: the filter that was installed before this one.
            Some(previous) => unsafe { previous(pointers) },
            // EXCEPTION_CONTINUE_SEARCH: on to Windows Error Reporting.
            None => 0,
        }
    }

    unsafe fn describe_as(pointers: *const EXCEPTION_POINTERS, fatal: bool) -> Line {
        let mut line = Line::new();
        let _ = write!(line, "{}", if fatal { "FATAL [" } else { "OBSERVED [" });
        // A thread Rust started has its name already, so this is a read;
        // on one a library started it is "?".
        let _ = write!(line, "{}", std::thread::current().name().unwrap_or("?"));
        let _ = write!(line, "] {}", if fatal { "crash" } else { "fault" });
        // SAFETY: as `on_exception` says.
        let record = unsafe { (*pointers).ExceptionRecord.as_ref() };
        let Some(record) = record else {
            let _ = writeln!(line);
            return line;
        };
        let code = record.ExceptionCode as u32;
        let _ = write!(line, ": {code:#010X}");
        if let Some((_, name)) = CODES.iter().find(|(c, _)| *c == code) {
            let _ = write!(line, " {name}");
        }
        if matches!(code, 0xC000_0005 | 0xC000_0006) && record.NumberParameters >= 2 {
            let what = match record.ExceptionInformation[0] {
                0 => "reading",
                1 => "writing",
                8 => "executing",
                _ => "at",
            };
            let _ = write!(line, ", {what} {:#x},", record.ExceptionInformation[1]);
        }
        where_(&mut line, record.ExceptionAddress as usize);
        let _ = writeln!(line);
        line
    }

    /// ` in foo.dll+0x1234`, or the bare address when no module has it.
    fn where_(line: &mut Line, address: usize) {
        let mut module: HMODULE = std::ptr::null_mut();
        let mut path = [0u16; 260];
        // SAFETY: the flags make GetModuleHandleExW take an address and
        // leave the module's reference count alone; the path is written
        // within the buffer's length.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                address as *const u16,
                &mut module,
            ) != 0
        };
        let len = if found {
            // SAFETY: as above.
            unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize }
        } else {
            0
        };
        if len == 0 {
            let _ = write!(line, " at {address:#x}");
            return;
        }
        // The name, decoded into a buffer on the stack.
        let mut name = Line::new();
        for c in char::decode_utf16(path[..len].iter().copied()) {
            let _ = name.write_char(c.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        let name = std::str::from_utf8(name.bytes()).unwrap_or("?");
        let offset = address.wrapping_sub(module as usize);
        let _ = write!(line, " in {}+{offset:#x}", file_name(name));
    }

    fn write(line: &Line) {
        let bytes = line.bytes();
        let put = |handle: HANDLE| {
            if handle.is_null() || handle as isize == -1 {
                return;
            }
            let mut written = 0u32;
            // SAFETY: a handle this process holds; a failed write is
            // ignored, there being nowhere left to say so.
            unsafe {
                WriteFile(
                    handle,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
            }
        };
        // SAFETY: GetStdHandle only reads the process's parameters.
        put(unsafe { GetStdHandle(STD_ERROR_HANDLE) });
        put(FILE.load(Ordering::SeqCst));
    }

    #[cfg(test)]
    mod r2d_tests {
        use super::*;
        use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;

        fn event(
            code: u32,
            address: usize,
            writing: bool,
        ) -> (EXCEPTION_RECORD, EXCEPTION_POINTERS) {
            // SAFETY: all fields are plain integers and pointers; zero is valid.
            let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
            record.ExceptionCode = code as i32;
            record.ExceptionAddress = address as *mut std::ffi::c_void;
            if matches!(code, 0xC000_0005 | 0xC000_0006) {
                record.NumberParameters = 2;
                record.ExceptionInformation[0] = if writing { 1 } else { 0 };
                record.ExceptionInformation[1] = 0x20;
            }
            let pointers = EXCEPTION_POINTERS {
                ExceptionRecord: &mut record as *mut EXCEPTION_RECORD,
                ContextRecord: std::ptr::null_mut(),
            };
            (record, pointers)
        }

        fn run_isolated(
            test: &str,
            marker: &str,
            extra_env: &[(&str, &str)],
        ) -> std::process::Output {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env(marker, "1");
            for (key, value) in extra_env {
                command.env(key, value);
            }
            command.output().expect("isolated crash observer test runs")
        }

        /// A fault observed first chance is written under its own heading,
        /// not as FATAL, and it neither claims the crash latch nor leaks
        /// into stderr or the log file when the process carries on normally.
        #[test]
        fn a_recoverable_observation_is_not_a_fatal_crash() {
            const CHILD: &str = "CONCAT_R2D_OBSERVER_CHILD";
            const LOG: &str = "CONCAT_R2D_OBSERVER_LOG";
            if std::env::var_os(CHILD).is_some() {
                let path = std::env::var_os(LOG).expect("observer child log path");
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .expect("observer child log file");
                keep(file);
                let (_record, mut pointers) = event(
                    0xC000_0005,
                    on_fatal_first_chance as *const () as usize,
                    true,
                );
                assert!(!CRASHING.load(Ordering::SeqCst));
                assert!(!OBSERVING.load(Ordering::SeqCst));
                // SAFETY: synthetic record is live for the call; no system
                // exception is raised and the observer reads only this record.
                let disposition = unsafe { on_fatal_first_chance(&mut pointers) };
                assert_eq!(disposition, 0);
                assert!(!CRASHING.load(Ordering::SeqCst));
                assert!(!OBSERVING.load(Ordering::SeqCst));
                println!("R2D recoverable observation returned");
                return;
            }
            let log = std::env::temp_dir()
                .join(format!("concat-r2d-observer-{}.log", std::process::id()));
            let _ = std::fs::remove_file(&log);
            let out = run_isolated(
                "crash::platform::r2d_tests::a_recoverable_observation_is_not_a_fatal_crash",
                CHILD,
                &[(LOG, log.to_str().expect("utf-8 temp path"))],
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let logged = std::fs::read_to_string(&log).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            assert!(out.status.success(), "child failed: {stdout}\n{stderr}");
            assert!(stdout.contains("R2D recoverable observation returned"));
            assert!(stderr.contains("OBSERVED ["), "{stderr}");
            assert!(!stderr.contains("FATAL ["), "{stderr}");
            assert!(logged.contains("OBSERVED ["), "{logged}");
            assert!(!logged.contains("FATAL ["), "{logged}");
        }

        /// A recoverable event followed by a different unhandled fault leaves
        /// the crash latch free: the later fault is reported once, with its
        /// own code and address, not the earlier one's.
        #[test]
        fn a_later_unhandled_fault_is_reported_once_after_an_observation() {
            const CHILD: &str = "CONCAT_R2D_LATER_CHILD";
            if std::env::var_os(CHILD).is_some() {
                let (_first, mut first) = event(
                    0xC000_0005,
                    on_fatal_first_chance as *const () as usize,
                    true,
                );
                // SAFETY: live synthetic record; only reads it.
                assert_eq!(unsafe { on_fatal_first_chance(&mut first) }, 0);
                assert!(!CRASHING.load(Ordering::SeqCst));
                let (_second, second) =
                    event(0xC000_0006, on_exception as *const () as usize, true);
                // SAFETY: live synthetic record; unhandled filter reads it.
                let first_answer = unsafe { on_exception(&second) };
                // A repeated call must not produce a second FATAL line.
                // SAFETY: same live record; previous filter is null here.
                let second_answer = unsafe { on_exception(&second) };
                assert_eq!(first_answer, 0);
                assert_eq!(second_answer, 0);
                assert!(CRASHING.load(Ordering::SeqCst));
                println!("R2D later fatal reported once");
                return;
            }
            let out = run_isolated(
                "crash::platform::r2d_tests::a_later_unhandled_fault_is_reported_once_after_an_observation",
                CHILD,
                &[],
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "child failed: {stdout}\n{stderr}");
            assert!(stdout.contains("R2D later fatal reported once"));
            assert!(stderr.contains("OBSERVED ["), "{stderr}");
            let fatal: Vec<&str> = stderr
                .lines()
                .filter(|line| line.starts_with("FATAL ["))
                .collect();
            assert_eq!(fatal.len(), 1, "{stderr}");
            assert!(fatal[0].contains("EXCEPTION_IN_PAGE_ERROR"), "{stderr}");
            assert!(fatal[0].contains("writing 0x20"), "{stderr}");
            assert!(fatal[0].contains(" in "), "{stderr}");
            assert!(!fatal[0].contains("0xC0000005"), "{stderr}");
        }

        /// A Rust panic caught inside the process is a normal first-chance
        /// exception, not a hardware crash: installed observers stay quiet
        /// and the process ends normally.
        #[test]
        fn a_caught_panic_is_not_reported_as_a_fatal_crash() {
            const CHILD: &str = "CONCAT_R2D_PANIC_CHILD";
            if std::env::var_os(CHILD).is_some() {
                // SAFETY: isolated child; handlers live for its whole run.
                unsafe { install() };
                let caught = std::panic::catch_unwind(|| panic!("controlled R2D panic"));
                assert!(caught.is_err());
                println!("R2D caught panic returned");
                return;
            }
            let out = run_isolated(
                "crash::platform::r2d_tests::a_caught_panic_is_not_reported_as_a_fatal_crash",
                CHILD,
                &[],
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "child failed: {stdout}\n{stderr}");
            assert!(stdout.contains("R2D caught panic returned"));
            assert!(!stderr.contains("FATAL ["), "{stderr}");
            assert!(!stderr.contains("OBSERVED ["), "{stderr}");
            assert!(!CRASHING.load(Ordering::SeqCst));
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub(super) fn keep(_: std::fs::File) {}
    pub(super) unsafe fn install() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn a_line_that_does_not_fit_is_cut_off() {
        let mut line = Line::new();
        for _ in 0..200 {
            let _ = write!(line, "0123456789");
        }
        assert_eq!(line.bytes().len(), 1024);
    }

    /// Crashes a copy of this test binary on purpose and reads what it
    /// left on standard error.
    #[test]
    fn a_crash_says_what_it_was_and_where() {
        const CHILD: &str = "CONCAT_CRASH_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            catch();
            // SAFETY: none; this is the crash.
            unsafe { std::ptr::without_provenance_mut::<u8>(0x10).write_volatile(1) };
            unreachable!("the write above should have crashed");
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "crash::tests::a_crash_says_what_it_was_and_where",
            ])
            .args(["--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let code = out
            .status
            .code()
            .map(|code| format!("{:#010X}", code as u32))
            .unwrap_or_else(|| "no exit code".to_owned());
        assert!(
            !out.status.success(),
            "the child did not crash ({code}): {stderr}"
        );
        let line = stderr
            .lines()
            .find(|line| line.starts_with("FATAL ["))
            .unwrap_or_else(|| panic!("no crash line (exit {code}) in: {stderr}"));
        #[cfg(unix)]
        assert!(
            line.contains("SIGSEGV") || line.contains("SIGBUS"),
            "{line}"
        );
        #[cfg(windows)]
        assert!(
            line.contains("EXCEPTION_ACCESS_VIOLATION, writing 0x10"),
            "{line}"
        );
        assert!(line.contains(" in "), "no module in: {line}");
    }

    #[test]
    fn a_module_is_named_without_its_folder() {
        assert_eq!(
            file_name(r"C:\Program Files\Concat\onnxruntime.dll"),
            "onnxruntime.dll"
        );
        assert_eq!(
            file_name("/usr/lib/libonnxruntime.so.1.28.0"),
            "libonnxruntime.so.1.28.0"
        );
        assert_eq!(file_name("concat"), "concat");
    }
}
