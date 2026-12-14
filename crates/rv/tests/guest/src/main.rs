//! The qwill-rv self-test guest. ecall 1 reads the input into a buffer and
//! returns its length; ecall 2 hands back the 64-byte result and halts.
#![no_std]
#![no_main]

include!("work.rs");

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { core::arch::asm!("ebreak", options(noreturn)) }
}

fn ecall2(n: u64, a0: u64, a1: u64) -> u64 {
    let r;
    unsafe { core::arch::asm!("ecall", in("a7") n, inlateout("a0") a0 => r, in("a1") a1) };
    r
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let mut buf = [0u8; 256];
    let len = ecall2(1, buf.as_mut_ptr() as u64, buf.len() as u64) as usize;
    let mut out = [0u8; 64];
    work(&buf[..len.min(buf.len())], &mut out);
    ecall2(2, out.as_ptr() as u64, out.len() as u64);
    loop {}
}
