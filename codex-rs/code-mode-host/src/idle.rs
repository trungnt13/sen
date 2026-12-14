//! Release cold instruction pages in the standalone static PIE after a burst.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::Instant;

static DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn last_cell_closed(cells: &Arc<Semaphore>) {
    let mut deadline = Instant::now() + Duration::from_millis(/*millis*/ 500);
    if DEADLINE.lock().unwrap().replace(deadline).is_some() {
        return;
    }
    let cells = Arc::clone(cells);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep_until(deadline).await;
            let mut next = DEADLINE.lock().unwrap();
            if let Some(later) = *next
                && later > deadline
            {
                deadline = later;
                continue;
            }
            *next = None;
            break;
        }
        if cells.available_permits() == super::MAX_ACTIVE_CELLS {
            // SAFETY: musl passes the main executable's program headers first.
            unsafe { libc::dl_iterate_phdr(Some(trim_text), std::ptr::null_mut()) };
        }
    });
}

unsafe extern "C" fn trim_text(
    info: *mut libc::dl_phdr_info,
    _: usize,
    _: *mut libc::c_void,
) -> i32 {
    // SAFETY: the loader keeps the headers valid throughout the callback.
    let info = unsafe { &*info };
    let headers =
        unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) };
    const PAGE: u64 = 4096;
    for header in headers {
        // Only full, immutable file pages. Never touch RELRO (private
        // relocations), data, JIT mappings or a page shared with another load.
        if header.p_type == libc::PT_LOAD && header.p_flags == (libc::PF_R | libc::PF_X) {
            let start = info.dlpi_addr + header.p_vaddr;
            let end = (start + header.p_filesz) & !(PAGE - 1);
            let begin = start.next_multiple_of(PAGE);
            if end > begin {
                // SAFETY: the x86-64 static PIE has no text relocations. These
                // pages fault back from the same file on subsequent execution.
                unsafe {
                    libc::madvise(begin as *mut _, (end - begin) as usize, libc::MADV_DONTNEED)
                };
            }
        }
    }
    1
}
