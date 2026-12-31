use super::{Capacity, Cpu, Sample};
use std::{mem, ptr, sync::LazyLock};

// Reuse a single Mach send right for the lifetime of the daemon.
#[allow(deprecated)]
static HOST: LazyLock<libc::host_t> = LazyLock::new(|| unsafe { libc::mach_host_self() });

pub(super) fn read(sample: &mut Sample) {
    // SAFETY: The Mach flavors match the output structures and counts (in
    // integer_t units). Both sysctls use byte counts and read-only buffers.
    // Zeroed integer fields also handle shorter VM replies on older Macs.
    unsafe {
        let mut cpu: libc::host_cpu_load_info = mem::zeroed();
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        if libc::host_statistics(
            *HOST,
            libc::HOST_CPU_LOAD_INFO,
            (&raw mut cpu).cast(),
            &mut count,
        ) == libc::KERN_SUCCESS
            && count == libc::HOST_CPU_LOAD_INFO_COUNT
        {
            let idle = u64::from(cpu.cpu_ticks[libc::CPU_STATE_IDLE as usize]);
            let total: u64 = cpu.cpu_ticks.into_iter().map(u64::from).sum();
            sample.ticks = Some(Cpu {
                busy: total - idle,
                idle,
            });
        }

        let mut vm: libc::vm_statistics64 = mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let mut total = 0u64;
        let mut len = mem::size_of_val(&total);
        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        if page_size > 0
            && libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut total).cast(),
                &mut len,
                ptr::null_mut(),
                0,
            ) == 0
            && total > 0
            && libc::host_statistics64(
                *HOST,
                libc::HOST_VM_INFO64,
                (&raw mut vm).cast(),
                &mut count,
            ) == libc::KERN_SUCCESS
        {
            // Approximate reclaimable RAM using free and inactive pages.
            let pages = u64::from(vm.free_count) + u64::from(vm.inactive_count);
            sample.ram = Some(Capacity {
                total,
                available: pages.saturating_mul(page_size as u64).min(total),
            });
        }

        let mut swap: libc::xsw_usage = mem::zeroed();
        let mut len = mem::size_of_val(&swap);
        if libc::sysctlbyname(
            c"vm.swapusage".as_ptr(),
            (&raw mut swap).cast(),
            &mut len,
            ptr::null_mut(),
            0,
        ) == 0
        {
            sample.swap = Some(Capacity {
                total: swap.xsu_total,
                available: swap.xsu_avail.min(swap.xsu_total),
            });
        }
    }
}
