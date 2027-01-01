//! IDT, exception, PIC 8259 dan dispatcher IRQ.
use crate::port::{inb, outb};
use crate::sync::IrqLock;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Clone, Copy)]
#[repr(C)]
struct Gate {
    offset_low: u16,
    selector: u16,
    ist: u8,
    flags: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl Gate {
    const EMPTY: Gate = Gate {
        offset_low: 0,
        selector: 0,
        ist: 0,
        flags: 0,
        offset_mid: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn new(handler: u64) -> Gate {
        Gate {
            offset_low: handler as u16,
            selector: KERNEL_CODE_SELECTOR,
            ist: 0,
            flags: 0x8E,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }

    fn user_callable(handler: u64) -> Gate {
        let mut gate = Self::new(handler);
        gate.flags = 0xEE;
        gate
    }
}

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u64,
}

#[repr(C, packed)]
struct GdtPointer {
    limit: u16,
    base: u64,
}

#[repr(C, packed)]
struct TaskStateSegment {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

#[repr(align(16))]
struct Ring0Stack([u8; 16 * 1024]);

const EMPTY_TSS: TaskStateSegment = TaskStateSegment {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: core::mem::size_of::<TaskStateSegment>() as u16,
};
const KERNEL_CODE_SELECTOR: u16 = 0x08;
const KERNEL_DATA_SELECTOR: u16 = 0x10;
const TSS_SELECTOR: u16 = 0x28;

static IDT: IrqLock<[Gate; 256]> = IrqLock::new([Gate::EMPTY; 256]);
static GDT: IrqLock<[u64; 7]> = IrqLock::new([0; 7]);
static TSS: IrqLock<TaskStateSegment> = IrqLock::new(EMPTY_TSS);
static RING0_STACK: Ring0Stack = Ring0Stack([0; 16 * 1024]);
static IRQ_HANDLERS: IrqLock<[Option<fn()>; 16]> = IrqLock::new([None; 16]);
static IDLE_WAIT_ACTIVE: AtomicBool = AtomicBool::new(false);
static IDLE_TICKS: AtomicU64 = AtomicU64::new(0);

// Save the complete interrupted context so the timer can switch Ring 3 tasks.
global_asm!(
    ".macro IRQ n",
    ".global irq_stub_\\n",
    "irq_stub_\\n:",
    "    push rax",
    "    push rbx",
    "    push rcx",
    "    push rdx",
    "    push rsi",
    "    push rdi",
    "    push rbp",
    "    push r8",
    "    push r9",
    "    push r10",
    "    push r11",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov rbx, rsp",
    "    mov edi, \\n",
    "    mov rsi, rbx",
    "    and rsp, -16",
    "    cld",
    "    call irq_dispatch",
    "    mov rsp, rax",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop r11",
    "    pop r10",
    "    pop r9",
    "    pop r8",
    "    pop rbp",
    "    pop rdi",
    "    pop rsi",
    "    pop rdx",
    "    pop rcx",
    "    pop rbx",
    "    pop rax",
    "    iretq",
    ".endm",
    "IRQ 0",
    "IRQ 1",
    "IRQ 2",
    "IRQ 3",
    "IRQ 4",
    "IRQ 5",
    "IRQ 6",
    "IRQ 7",
    "IRQ 8",
    "IRQ 9",
    "IRQ 10",
    "IRQ 11",
    "IRQ 12",
    "IRQ 13",
    "IRQ 14",
    "IRQ 15",
    ".global apic_spurious_stub",
    "apic_spurious_stub:",
    "    iretq",
);

macro_rules! exception_stubs {
    ($($name:ident)*) => {{
        unsafe extern "C" { $(fn $name();)* }
        [$($name as *const () as u64),*]
    }};
}

unsafe extern "C" {
    fn irq_stub_0();
    fn irq_stub_1();
    fn irq_stub_2();
    fn irq_stub_3();
    fn irq_stub_4();
    fn irq_stub_5();
    fn irq_stub_6();
    fn irq_stub_7();
    fn irq_stub_8();
    fn irq_stub_9();
    fn irq_stub_10();
    fn irq_stub_11();
    fn irq_stub_12();
    fn irq_stub_13();
    fn irq_stub_14();
    fn irq_stub_15();
    fn apic_spurious_stub();
    fn syscall_entry();
}

pub fn init() {
    init_gdt();
    let exceptions = exception_stubs!(
        isr0 isr1 isr2 isr3 isr4 isr5 isr6 isr7 isr8 isr9 isr10 isr11 isr12 isr13 isr14 isr15
        isr16 isr17 isr18 isr19 isr20 isr21 isr22 isr23 isr24 isr25 isr26 isr27 isr28 isr29
        isr30 isr31
    );
    IDT.with(|idt| {
        for (gate, handler) in idt.iter_mut().zip(exceptions) {
            *gate = Gate::new(handler);
        }
        let irq_stubs = [
            irq_stub_0 as *const () as u64,
            irq_stub_1 as *const () as u64,
            irq_stub_2 as *const () as u64,
            irq_stub_3 as *const () as u64,
            irq_stub_4 as *const () as u64,
            irq_stub_5 as *const () as u64,
            irq_stub_6 as *const () as u64,
            irq_stub_7 as *const () as u64,
            irq_stub_8 as *const () as u64,
            irq_stub_9 as *const () as u64,
            irq_stub_10 as *const () as u64,
            irq_stub_11 as *const () as u64,
            irq_stub_12 as *const () as u64,
            irq_stub_13 as *const () as u64,
            irq_stub_14 as *const () as u64,
            irq_stub_15 as *const () as u64,
        ];
        for (irq, handler) in irq_stubs.into_iter().enumerate() {
            idt[32 + irq] = Gate::new(handler);
            idt[0x30 + irq] = Gate::new(handler);
        }
        idt[0xFF] = Gate::new(apic_spurious_stub as *const () as u64);
        idt[0x80] = Gate::user_callable(syscall_entry as *const () as u64);
        let pointer = IdtPointer {
            limit: (core::mem::size_of_val(idt) - 1) as u16,
            base: idt.as_ptr() as u64,
        };
        // SAFETY: IDT bersifat statik dan sudah terisi.
        unsafe { asm!("lidt [{}]", in(reg) &pointer) };
    });
    remap_pic();
    register_irq_handler(0, crate::timer::tick).expect("timer IRQ registration failed");
    register_irq_handler(1, crate::keyboard::on_irq).expect("keyboard IRQ registration failed");
    register_irq_handler(12, crate::mouse::on_irq).expect("mouse IRQ registration failed");
}

pub fn set_kernel_stack(stack_top: u64) {
    TSS.with(|tss| {
        // SAFETY: update only the packed TSS RSP0 field while holding its lock.
        unsafe { core::ptr::addr_of_mut!((*tss).rsp[0]).write_unaligned(stack_top) };
    });
}

pub fn default_kernel_stack_top() -> u64 {
    let stack_base = core::ptr::addr_of!(RING0_STACK.0) as u64;
    stack_base + core::mem::size_of::<Ring0Stack>() as u64
}

pub(crate) fn registered_irq_mask() -> [bool; 16] {
    IRQ_HANDLERS.with(|handlers| core::array::from_fn(|irq| handlers[irq].is_some()))
}

pub(crate) fn mask_pic() {
    unsafe {
        outb(0x21, 0xFF);
        outb(0xA1, 0xFF);
    }
}

fn init_gdt() {
    TSS.with(|tss| {
        let tss_ptr = tss as *mut TaskStateSegment;
        let stack_base = core::ptr::addr_of!(RING0_STACK.0) as u64;
        let stack_top = stack_base + core::mem::size_of::<Ring0Stack>() as u64;
        unsafe {
            core::ptr::addr_of_mut!((*tss_ptr).rsp[0]).write_unaligned(stack_top);
            core::ptr::addr_of_mut!((*tss_ptr).iomap_base)
                .write_unaligned(core::mem::size_of::<TaskStateSegment>() as u16);
        }

        GDT.with(|gdt| {
            gdt[0] = 0;
            gdt[1] = 0x0020_9A00_0000_0000;
            gdt[2] = 0x0000_9200_0000_0000;
            gdt[3] = 0x00AF_F200_0000_FFFF;
            gdt[4] = 0x00AF_FA00_0000_FFFF;
            let base = tss_ptr as u64;
            let limit = (core::mem::size_of::<TaskStateSegment>() - 1) as u64;
            gdt[5] = (limit & 0xFFFF)
                | ((base & 0x00FF_FFFF) << 16)
                | (0x89 << 40)
                | (((limit >> 16) & 0xF) << 48)
                | ((base & 0xFF00_0000) << 32);
            gdt[6] = base >> 32;

            let pointer = GdtPointer {
                limit: (core::mem::size_of_val(gdt) - 1) as u16,
                base: gdt.as_ptr() as u64,
            };
            unsafe {
                asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
                asm!(
                    "mov ax, {data_selector}",
                    "mov ds, ax",
                    "mov es, ax",
                    "mov ss, ax",
                    data_selector = const KERNEL_DATA_SELECTOR,
                    out("ax") _,
                    options(nostack, preserves_flags)
                );
                asm!(
                    "mov ax, {tss_selector}",
                    "ltr ax",
                    tss_selector = const TSS_SELECTOR,
                    out("ax") _,
                    options(nostack, preserves_flags)
                );
            }
        });
    });
}

fn remap_pic() {
    // Semua IRQ tetap tertutup sampai drivernya mendaftarkan handler.
    let writes: [(u16, u8); 10] = [
        (0x20, 0x11),
        (0xA0, 0x11),
        (0x21, 0x20),
        (0xA1, 0x28),
        (0x21, 0x04),
        (0xA1, 0x02),
        (0x21, 0x01),
        (0xA1, 0x01),
        (0x21, 0xFF),
        (0xA1, 0xFF),
    ];
    for (port, value) in writes {
        unsafe {
            outb(port, value);
            outb(0x80, 0);
        }
    }
}

pub fn register_irq_handler(irq: u8, handler: fn()) -> Result<(), &'static str> {
    if irq >= 16 || irq == 2 {
        return Err("nomor IRQ tidak valid atau dicadangkan");
    }
    let registered = IRQ_HANDLERS.with(|handlers| {
        let slot = &mut handlers[irq as usize];
        if slot.is_some() {
            false
        } else {
            *slot = Some(handler);
            true
        }
    });
    if !registered {
        return Err("IRQ sudah memiliki handler");
    }

    unsafe {
        if irq < 8 {
            let mask = inb(0x21) & !(1 << irq);
            outb(0x21, mask);
        } else {
            let mask = inb(0xA1) & !(1 << (irq - 8));
            outb(0xA1, mask);
            let master_mask = inb(0x21) & !(1 << 2);
            outb(0x21, master_mask);
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
extern "C" fn irq_dispatch(irq: u32, context: usize) -> usize {
    let Ok(irq) = u8::try_from(irq) else {
        return context;
    };
    if irq >= 16 {
        return context;
    }
    // SAFETY: irq stubs pass the saved general-register frame; CS follows
    // the fifteen saved registers and the interrupted RIP.
    let saved_cs = unsafe { ((context as *const u64).add(16)).read_unaligned() };
    let from_user = saved_cs & 3 == 3;
    if irq == 0
        && !from_user
        && crate::scheduler::is_kernel_context()
        && IDLE_WAIT_ACTIVE.load(Ordering::Acquire)
    {
        IDLE_TICKS.fetch_add(1, Ordering::Relaxed);
    }
    if !crate::apic::is_enabled() && is_spurious_irq(irq) {
        if irq == 15 {
            unsafe { outb(0x20, 0x20) };
        }
        return context;
    }

    let handler = IRQ_HANDLERS.with(|handlers| handlers[irq as usize]);
    if let Some(handler) = handler {
        handler();
    }
    if crate::apic::is_enabled() {
        crate::apic::end_of_interrupt();
    } else {
        send_eoi(irq);
    }
    if irq == 0 {
        crate::scheduler::on_timer(context, from_user)
    } else {
        context
    }
}

fn is_spurious_irq(irq: u8) -> bool {
    match irq {
        7 => {
            unsafe { outb(0x20, 0x0B) };
            unsafe { inb(0x20) & 0x80 == 0 }
        }
        15 => {
            unsafe { outb(0xA0, 0x0B) };
            unsafe { inb(0xA0) & 0x80 == 0 }
        }
        _ => false,
    }
}

fn send_eoi(irq: u8) {
    unsafe {
        if irq >= 8 {
            outb(0xA0, 0x20);
        }
        outb(0x20, 0x20);
    }
}

const NAMES: [&str; 15] = [
    "Divide Error",
    "Debug",
    "NMI",
    "Breakpoint",
    "Overflow",
    "Bound Range",
    "Invalid Opcode",
    "Device Not Available",
    "Double Fault",
    "Coprocessor Overrun",
    "Invalid TSS",
    "Segment Not Present",
    "Stack-Segment Fault",
    "General Protection Fault",
    "Page Fault",
];

/// Dipanggil dari isr.asm. Mengembalikan 0 berarti CPU dihentikan.
#[unsafe(no_mangle)]
extern "C" fn isr_handler(number: u64, error: u64, rip: u64, stack: usize) -> usize {
    let name = NAMES.get(number as usize).copied().unwrap_or("Reserved");
    println!("\n=== EXCEPTION: {} (#{}) ===", name, number);
    println!("  err={:#x} rip={:#018x}", error, rip);
    if number == 14 {
        let address: u64;
        unsafe { asm!("mov {}, cr2", out(reg) address) };
        println!("  cr2={:#018x}", address);
    }
    if number == 3 {
        return stack;
    }

    // The saved CS is at the same frame offset for exceptions with or without an error code.
    let saved_cs = unsafe { ((stack as *const u64).add(18)).read_unaligned() };
    if saved_cs & 3 == 3 {
        println!("Ring 3 process stopped after an exception.");
        if crate::scheduler::is_active() {
            crate::scheduler::terminate_current(number);
            return 2;
        }
        crate::syscall::abort_user(number);
        return 1;
    }
    0
}

pub fn enable() {
    unsafe { asm!("sti") }
}

pub fn disable() {
    unsafe { asm!("cli") }
}

pub fn wait() {
    IDLE_WAIT_ACTIVE.store(true, Ordering::Release);
    unsafe { asm!("hlt") };
    IDLE_WAIT_ACTIVE.store(false, Ordering::Release);
}

pub fn idle_ticks() -> u64 {
    IDLE_TICKS.load(Ordering::Relaxed)
}

pub fn halt_forever() -> ! {
    loop {
        unsafe { asm!("cli", "hlt") }
    }
}

pub fn reboot() -> ! {
    unsafe {
        while inb(0x64) & 0x02 != 0 {}
        outb(0x64, 0xFE);
    }
    halt_forever()
}
