//! Small fixed-capacity round-robin scheduler for Ring 3 ELF tasks.
use crate::{elf, interrupts, sync::IrqLock, vmm};

const MAX_TASKS: usize = 2;
const KERNEL_STACK_SIZE: usize = 16 * 1024;

#[repr(align(16))]
struct KernelStack([u8; KERNEL_STACK_SIZE]);

#[repr(C)]
struct ContextFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskStatus {
    Empty,
    Runnable,
    Running,
    Exited,
}

struct Task {
    status: TaskStatus,
    address_space: Option<vmm::AddressSpace>,
    context_rsp: usize,
    exit_status: i64,
    kernel_stack: KernelStack,
}

impl Task {
    const fn new() -> Self {
        Self {
            status: TaskStatus::Empty,
            address_space: None,
            context_rsp: 0,
            exit_status: 0,
            kernel_stack: KernelStack([0; KERNEL_STACK_SIZE]),
        }
    }

    fn kernel_stack_top(&self) -> u64 {
        self.kernel_stack.0.as_ptr() as u64 + KERNEL_STACK_SIZE as u64
    }

    fn root(&self) -> u64 {
        vmm::address_space_root(self.address_space.as_ref().unwrap())
    }
}

struct SchedulerState {
    tasks: [Task; MAX_TASKS],
    count: usize,
    current: usize,
    active: bool,
    kernel_root: u64,
    pending_context: usize,
    timer_switches: u64,
}

impl SchedulerState {
    const fn new() -> Self {
        Self {
            tasks: [Task::new(), Task::new()],
            count: 0,
            current: 0,
            active: false,
            kernel_root: 0,
            pending_context: 0,
            timer_switches: 0,
        }
    }
}

static STATE: IrqLock<SchedulerState> = IrqLock::new(SchedulerState::new());

pub fn is_active() -> bool {
    STATE.with(|state| state.active)
}

#[unsafe(no_mangle)]
extern "C" fn scheduler_activate() {
    STATE.with(|state| state.active = true);
}

pub fn on_timer(interrupted_context: usize) -> usize {
    let selection = STATE.with(|state| {
        if !state.active || state.count < 2 {
            return None;
        }
        let current = state.current;
        state.tasks[current].context_rsp = interrupted_context;
        let next = next_runnable(state, current)?;
        state.tasks[current].status = TaskStatus::Runnable;
        state.tasks[next].status = TaskStatus::Running;
        state.current = next;
        state.timer_switches = state.timer_switches.saturating_add(1);
        Some(task_selection(state, next))
    });
    if let Some((root, stack_top, context_rsp)) = selection {
        vmm::restore_address_space(root);
        interrupts::set_kernel_stack(stack_top);
        context_rsp
    } else {
        interrupted_context
    }
}

pub fn exit_current(status: i64) {
    let (selection, kernel_root) = STATE.with(|state| {
        if !state.active || state.current >= state.count {
            return (None, None);
        }
        let current = state.current;
        state.tasks[current].status = TaskStatus::Exited;
        state.tasks[current].exit_status = status;
        if let Some(next) = next_runnable(state, current) {
            state.tasks[next].status = TaskStatus::Running;
            state.current = next;
            let selection = task_selection(state, next);
            state.pending_context = selection.2;
            (Some(selection), None)
        } else {
            state.active = false;
            state.pending_context = 0;
            (None, Some(state.kernel_root))
        }
    });

    if let Some((root, stack_top, _)) = selection {
        vmm::restore_address_space(root);
        interrupts::set_kernel_stack(stack_top);
    } else if let Some(root) = kernel_root {
        vmm::restore_address_space(root);
        interrupts::set_kernel_stack(interrupts::default_kernel_stack_top());
    }
}

pub fn take_pending_context() -> usize {
    STATE.with(|state| {
        let context = state.pending_context;
        state.pending_context = 0;
        context
    })
}

#[unsafe(no_mangle)]
extern "C" fn scheduler_take_pending_context() -> usize {
    take_pending_context()
}

pub fn terminate_current(exception: u64) {
    crate::syscall::abort_user(exception);
    exit_current(-1);
}

pub fn run_preemption_test(image: &[u8]) -> Result<(), &'static str> {
    let (first_space, first_image, kernel_root) = prepare_image(image)?;
    let (second_space, second_image, _) = match prepare_image(image) {
        Ok(prepared) => prepared,
        Err(error) => {
            vmm::destroy_address_space(first_space)?;
            return Err(error);
        }
    };

    let initialized = STATE.with(|state| {
        if state.active {
            return false;
        }
        state.tasks = [Task::new(), Task::new()];
        state.tasks[0].status = TaskStatus::Running;
        state.tasks[0].address_space = Some(first_space);
        state.tasks[1].status = TaskStatus::Runnable;
        state.tasks[1].address_space = Some(second_space);
        state.tasks[1].context_rsp =
            initialize_context(&mut state.tasks[1].kernel_stack, second_image);
        state.count = MAX_TASKS;
        state.current = 0;
        state.kernel_root = kernel_root;
        state.pending_context = 0;
        state.timer_switches = 0;
        state.active = false;
        true
    });
    if !initialized {
        vmm::destroy_address_space(first_space)?;
        vmm::destroy_address_space(second_space)?;
        return Err("scheduler sedang aktif");
    }

    crate::syscall::reset_exit_status();
    vmm::restore_address_space(vmm::address_space_root(&first_space));
    let first_stack_top = STATE.with(|state| state.tasks[0].kernel_stack_top());
    interrupts::set_kernel_stack(first_stack_top);
    // SAFETY: ELF mappings and user stack are loaded; scheduler activation occurs
    // with interrupts disabled immediately before the Ring 3 iret.
    unsafe {
        crate::syscall::enter_scheduled_user_mode(first_image.entry, first_image.stack_pointer)
    };

    let (passed, switches, spaces) = STATE.with(|state| {
        let passed = !state.active
            && state.timer_switches != 0
            && state.tasks[..state.count]
                .iter()
                .all(|task| task.status == TaskStatus::Exited && task.exit_status == 0);
        let switches = state.timer_switches;
        let first = state.tasks[0].address_space.take();
        let second = state.tasks[1].address_space.take();
        state.tasks = [Task::new(), Task::new()];
        state.count = 0;
        state.current = 0;
        state.pending_context = 0;
        (passed, switches, [first, second])
    });
    vmm::restore_address_space(kernel_root);
    interrupts::set_kernel_stack(interrupts::default_kernel_stack_top());
    for space in spaces.into_iter().flatten() {
        vmm::destroy_address_space(space)?;
    }
    if !passed {
        return Err("scheduler belum membuktikan preemption round-robin");
    }
    println!(
        "Round-robin timer preemption passed ({} task switches).",
        switches
    );
    Ok(())
}

fn prepare_image(image: &[u8]) -> Result<(vmm::AddressSpace, elf::LoadedImage, u64), &'static str> {
    let address_space = vmm::create_address_space()?;
    let kernel_root = vmm::activate_address_space(&address_space);
    match elf::load(image) {
        Ok(loaded) => {
            vmm::restore_address_space(kernel_root);
            Ok((address_space, loaded, kernel_root))
        }
        Err(error) => {
            vmm::restore_address_space(kernel_root);
            vmm::destroy_address_space(address_space)?;
            Err(error)
        }
    }
}

fn initialize_context(stack: &mut KernelStack, image: elf::LoadedImage) -> usize {
    let top = stack.0.as_mut_ptr() as usize + KERNEL_STACK_SIZE;
    let frame_address = top - core::mem::size_of::<ContextFrame>();
    // SAFETY: the aligned per-task stack has room for this initialized iret context.
    unsafe {
        (frame_address as *mut ContextFrame).write(ContextFrame {
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            r11: 0,
            r10: 0,
            r9: 0,
            r8: 0,
            rbp: 0,
            rdi: 0,
            rsi: 0,
            rdx: 0,
            rcx: 0,
            rbx: 0,
            rax: 0,
            rip: image.entry,
            cs: 0x23,
            rflags: 0x202,
            rsp: image.stack_pointer,
            ss: 0x1B,
        });
    }
    frame_address
}

fn next_runnable(state: &SchedulerState, current: usize) -> Option<usize> {
    (1..=state.count)
        .map(|step| (current + step) % state.count)
        .find(|&index| state.tasks[index].status == TaskStatus::Runnable)
}

fn task_selection(state: &SchedulerState, index: usize) -> (u64, u64, usize) {
    (
        state.tasks[index].root(),
        state.tasks[index].kernel_stack_top(),
        state.tasks[index].context_rsp,
    )
}
