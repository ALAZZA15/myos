//! Fixed-capacity preemptive scheduler for Ring 3 ELF processes.
use crate::{elf, interrupts, sync::IrqLock, vmm};

pub const MAX_PROCESSES: usize = 8;
const MAX_TASKS: usize = MAX_PROCESSES;
const PROCESS_NAME_SIZE: usize = 24;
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
pub enum ProcessStatus {
    Empty,
    Runnable,
    Running,
    Exited,
}

impl ProcessStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => "EMPTY",
            Self::Runnable => "READY",
            Self::Running => "RUNNING",
            Self::Exited => "EXITED",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ProcessInfo {
    pub pid: u32,
    pub status: ProcessStatus,
    pub memory_bytes: usize,
    name: [u8; PROCESS_NAME_SIZE],
    name_len: usize,
}

impl ProcessInfo {
    pub const EMPTY: Self = Self {
        pid: 0,
        status: ProcessStatus::Empty,
        memory_bytes: 0,
        name: [0; PROCESS_NAME_SIZE],
        name_len: 0,
    };

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len])
            .expect("process names are validated as ASCII")
    }
}

struct Task {
    pid: u32,
    name: [u8; PROCESS_NAME_SIZE],
    name_len: usize,
    status: ProcessStatus,
    address_space: Option<vmm::AddressSpace>,
    context_rsp: usize,
    exit_status: i64,
    memory_bytes: usize,
    kernel_stack: KernelStack,
}

impl Task {
    const fn new() -> Self {
        Self {
            pid: 0,
            name: [0; PROCESS_NAME_SIZE],
            name_len: 0,
            status: ProcessStatus::Empty,
            address_space: None,
            context_rsp: 0,
            exit_status: 0,
            memory_bytes: 0,
            kernel_stack: KernelStack([0; KERNEL_STACK_SIZE]),
        }
    }

    fn kernel_stack_top(&self) -> u64 {
        self.kernel_stack.0.as_ptr() as u64 + KERNEL_STACK_SIZE as u64
    }

    fn root(&self) -> u64 {
        vmm::address_space_root(self.address_space.as_ref().unwrap())
    }

    fn process_info(&self) -> ProcessInfo {
        ProcessInfo {
            pid: self.pid,
            status: self.status,
            memory_bytes: self.memory_bytes,
            name: self.name,
            name_len: self.name_len,
        }
    }
}

struct SchedulerState {
    tasks: [Task; MAX_TASKS],
    count: usize,
    current: Option<usize>,
    last_scheduled: usize,
    active: bool,
    kernel_root: u64,
    kernel_context: usize,
    pending_context: usize,
    next_pid: u32,
    timer_switches: u64,
}

impl SchedulerState {
    const fn new() -> Self {
        Self {
            tasks: [const { Task::new() }; MAX_TASKS],
            count: 0,
            current: None,
            last_scheduled: 0,
            active: false,
            kernel_root: 0,
            kernel_context: 0,
            pending_context: 0,
            next_pid: 1,
            timer_switches: 0,
        }
    }

    fn has_runnable(&self) -> bool {
        self.tasks[..self.count]
            .iter()
            .any(|task| task.status == ProcessStatus::Runnable)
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

pub fn is_kernel_context() -> bool {
    STATE.with(|state| state.current.is_none())
}

pub fn process_snapshot(output: &mut [ProcessInfo]) -> usize {
    STATE.with(|state| {
        let mut written = 0;
        for task in &state.tasks[..state.count] {
            if task.status == ProcessStatus::Empty || written == output.len() {
                continue;
            }
            output[written] = task.process_info();
            written += 1;
        }
        written
    })
}

pub fn spawn_elf(name: &str, image: &[u8]) -> Result<u32, &'static str> {
    if name.is_empty()
        || name.len() > PROCESS_NAME_SIZE
        || !name.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err("nama proses harus 1-24 karakter ASCII");
    }

    let (address_space, loaded, kernel_root) = prepare_image(image)?;
    let result = STATE.with(|state| {
        if state.current.is_some() {
            return Err("proses hanya dapat dimuat dari konteks kernel");
        }
        let Some(index) = state.tasks.iter().position(|task| {
            task.status == ProcessStatus::Empty || task.status == ProcessStatus::Exited
        }) else {
            return Err("kapasitas proses penuh");
        };

        let pid = state.next_pid;
        state.next_pid = state.next_pid.wrapping_add(1).max(1);
        let task = &mut state.tasks[index];
        task.pid = pid;
        task.name.fill(0);
        task.name[..name.len()].copy_from_slice(name.as_bytes());
        task.name_len = name.len();
        task.status = ProcessStatus::Runnable;
        task.address_space = Some(address_space);
        task.context_rsp = initialize_context(&mut task.kernel_stack, loaded);
        task.exit_status = 0;
        task.memory_bytes = loaded.memory_bytes;
        state.count = state.count.max(index + 1);
        state.kernel_root = kernel_root;
        state.active = true;
        Ok(pid)
    });

    if result.is_err() {
        vmm::destroy_address_space(address_space)?;
    }
    result
}

pub fn terminate(pid: u32) -> Result<(), &'static str> {
    let address_space = STATE.with(|state| {
        if state.current.is_some() {
            return Err("terminasi hanya diizinkan pada boundary kernel");
        }
        let Some(task) = state.tasks[..state.count]
            .iter_mut()
            .find(|task| task.pid == pid && task.status != ProcessStatus::Empty)
        else {
            return Err("PID tidak ditemukan");
        };
        if task.status == ProcessStatus::Exited {
            return Err("proses sudah berhenti");
        }

        task.status = ProcessStatus::Exited;
        task.exit_status = -9;
        task.context_rsp = 0;
        let address_space = task.address_space.take();
        state.active = state.has_runnable();
        Ok(address_space)
    })?;

    if let Some(address_space) = address_space {
        vmm::destroy_address_space(address_space)?;
    }
    Ok(())
}

/// `interrupted_context` is the register frame built by `isr.asm`.
pub fn on_timer(interrupted_context: usize, from_user: bool) -> usize {
    enum Switch {
        None,
        Task(u64, u64, usize),
        Kernel(u64, u64, usize),
    }

    let switch = STATE.with(|state| {
        if !state.active {
            return Switch::None;
        }

        if from_user {
            let Some(current) = state.current else {
                return Switch::None;
            };
            state.tasks[current].context_rsp = interrupted_context;
            state.tasks[current].status = ProcessStatus::Runnable;

            if state.kernel_context != 0 {
                let context = state.kernel_context;
                state.kernel_context = 0;
                state.current = None;
                state.active = state.has_runnable();
                Switch::Kernel(
                    state.kernel_root,
                    interrupts::default_kernel_stack_top(),
                    context,
                )
            } else if let Some(next) = next_runnable(state, current) {
                select_task(state, next);
                let (root, stack_top, context_rsp) = task_selection(state, next);
                Switch::Task(root, stack_top, context_rsp)
            } else {
                state.tasks[current].status = ProcessStatus::Running;
                Switch::None
            }
        } else {
            // A timer interrupt inside a Ring 3 syscall must finish on that task's
            // kernel stack rather than overwrite the saved GUI/kernel context.
            if state.current.is_some() {
                return Switch::None;
            }
            let Some(next) = next_runnable(state, state.last_scheduled) else {
                state.active = false;
                return Switch::None;
            };
            state.kernel_context = interrupted_context;
            select_task(state, next);
            let (root, stack_top, context_rsp) = task_selection(state, next);
            Switch::Task(root, stack_top, context_rsp)
        }
    });

    match switch {
        Switch::None => interrupted_context,
        Switch::Task(root, stack_top, context_rsp) => {
            vmm::restore_address_space(root);
            interrupts::set_kernel_stack(stack_top);
            context_rsp
        }
        Switch::Kernel(root, stack_top, context_rsp) => {
            vmm::restore_address_space(root);
            interrupts::set_kernel_stack(stack_top);
            context_rsp
        }
    }
}

fn select_task(state: &mut SchedulerState, index: usize) {
    state.tasks[index].status = ProcessStatus::Running;
    state.current = Some(index);
    state.last_scheduled = index;
    state.timer_switches = state.timer_switches.saturating_add(1);
}

pub fn exit_current(status: i64) {
    enum Exit {
        None,
        Switch(u64, u64, Option<vmm::AddressSpace>),
        ReturnToKernel(u64, usize, Option<vmm::AddressSpace>),
        ReturnToTest(u64, Option<vmm::AddressSpace>),
    }

    let exit = STATE.with(|state| {
        let Some(current) = state.current else {
            return Exit::None;
        };
        let task = &mut state.tasks[current];
        task.status = ProcessStatus::Exited;
        task.exit_status = status;
        task.context_rsp = 0;
        let address_space = task.address_space.take();

        if state.kernel_context != 0 {
            let context = state.kernel_context;
            state.kernel_context = 0;
            state.current = None;
            state.active = state.has_runnable();
            Exit::ReturnToKernel(state.kernel_root, context, address_space)
        } else if let Some(next) = next_runnable(state, current) {
            select_task(state, next);
            let (root, stack_top, context_rsp) = task_selection(state, next);
            state.pending_context = context_rsp;
            Exit::Switch(root, stack_top, address_space)
        } else {
            state.active = false;
            state.current = None;
            state.pending_context = 0;
            Exit::ReturnToTest(state.kernel_root, address_space)
        }
    });

    let (root, stack_top, address_space) = match exit {
        Exit::None => return,
        Exit::Switch(root, stack_top, address_space) => (root, stack_top, address_space),
        Exit::ReturnToKernel(root, context, address_space) => {
            STATE.with(|state| state.pending_context = context);
            (root, interrupts::default_kernel_stack_top(), address_space)
        }
        Exit::ReturnToTest(root, address_space) => {
            (root, interrupts::default_kernel_stack_top(), address_space)
        }
    };
    vmm::restore_address_space(root);
    interrupts::set_kernel_stack(stack_top);
    if let Some(address_space) = address_space {
        if let Err(error) = vmm::destroy_address_space(address_space) {
            println!("Failed to release process address space: {}", error);
        }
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
        if state.active || state.current.is_some() {
            return false;
        }
        state.tasks = [const { Task::new() }; MAX_TASKS];
        set_test_task(
            &mut state.tasks[0],
            1,
            "scheduler-a",
            first_space,
            first_image,
        );
        set_test_task(
            &mut state.tasks[1],
            2,
            "scheduler-b",
            second_space,
            second_image,
        );
        state.count = 2;
        state.current = Some(0);
        state.last_scheduled = 0;
        state.kernel_root = kernel_root;
        state.kernel_context = 0;
        state.pending_context = 0;
        state.timer_switches = 0;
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

    let (passed, switches) = STATE.with(|state| {
        let passed = !state.active
            && state.timer_switches != 0
            && state.tasks[..state.count]
                .iter()
                .all(|task| task.status == ProcessStatus::Exited && task.exit_status == 0);
        let switches = state.timer_switches;
        state.tasks = [const { Task::new() }; MAX_TASKS];
        state.count = 0;
        state.current = None;
        state.last_scheduled = 0;
        state.kernel_context = 0;
        state.pending_context = 0;
        (passed, switches)
    });
    vmm::restore_address_space(kernel_root);
    interrupts::set_kernel_stack(interrupts::default_kernel_stack_top());
    if !passed {
        return Err("scheduler belum membuktikan preemption round-robin");
    }
    println!(
        "Round-robin timer preemption passed ({} task switches).",
        switches
    );
    Ok(())
}

fn set_test_task(
    task: &mut Task,
    pid: u32,
    name: &str,
    address_space: vmm::AddressSpace,
    image: elf::LoadedImage,
) {
    task.pid = pid;
    task.name[..name.len()].copy_from_slice(name.as_bytes());
    task.name_len = name.len();
    task.status = if pid == 1 {
        ProcessStatus::Running
    } else {
        ProcessStatus::Runnable
    };
    task.address_space = Some(address_space);
    task.context_rsp = if pid == 1 {
        0
    } else {
        initialize_context(&mut task.kernel_stack, image)
    };
    task.memory_bytes = image.memory_bytes;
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
    if state.count == 0 {
        return None;
    }
    (1..=state.count)
        .map(|step| (current + step) % state.count)
        .find(|&index| state.tasks[index].status == ProcessStatus::Runnable)
}

fn task_selection(state: &SchedulerState, index: usize) -> (u64, u64, usize) {
    (
        state.tasks[index].root(),
        state.tasks[index].kernel_stack_top(),
        state.tasks[index].context_rsp,
    )
}
