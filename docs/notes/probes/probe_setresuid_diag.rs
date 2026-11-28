fn main() {
    unsafe {
        let r = libc::setresuid(u32::MAX, 1, u32::MAX);
        println!("setresuid(MAX,1,MAX)={} errno={:?}", r, std::io::Error::last_os_error());
        let r2 = libc::setresuid(u32::MAX, 0, u32::MAX);
        println!("setresuid(MAX,0,MAX)={} errno={:?}", r2, std::io::Error::last_os_error());
        let r3 = libc::sched_getscheduler(0);
        println!("sched_getscheduler(0)={} errno={:?}", r3, std::io::Error::last_os_error());
        let r5 = libc::syscall(libc::SYS_setresuid, u32::MAX, 1u64, u32::MAX);
        println!("raw setresuid={} errno={:?}", r5, std::io::Error::last_os_error());
        let r6 = libc::syscall(libc::SYS_sched_getscheduler, 0usize);
        println!("raw sched_getscheduler={} errno={:?}", r6, std::io::Error::last_os_error());
    }
}
