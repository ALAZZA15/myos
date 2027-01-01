; Ring 3 entry and int 0x80 syscall stub.
BITS 64

extern syscall_dispatch
extern USER_KERNEL_RFLAGS
extern USER_KERNEL_RSP
extern scheduler_take_pending_context
extern scheduler_activate

section .text

global syscall_entry
global enter_user_mode
global enter_scheduled_user_mode
global user_exception_return

syscall_entry:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    mov rdi, rsp
    mov rbx, rsp
    and rsp, -16
    cld
    call syscall_dispatch
    mov rsp, rbx
    cmp rax, 0
    je .resume_user
    cmp rax, 1
    je .user_exit
    cmp rax, 2
    jne .user_exit
    call scheduler_take_pending_context
    test rax, rax
    jz .user_exit
    mov rsp, rax
    jmp .restore_user_context

.resume_user:
    mov rsp, rbx
.restore_user_context:
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    iretq

.user_exit:
    jmp user_exception_return

user_exception_return:
    cli
    mov rsp, [rel USER_KERNEL_RSP]
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    push qword [rel USER_KERNEL_RFLAGS]
    popfq
    ret

enter_user_mode:
    pushfq
    pop rax
    mov [rel USER_KERNEL_RFLAGS], rax
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rel USER_KERNEL_RSP], rsp

    push qword 0x1B
    push rsi
    push qword 0x202
    push qword 0x23
    push rdi
    mov ax, 0x1B
    mov ds, ax
    mov es, ax
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor edi, edi
    xor ebp, ebp
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq

enter_scheduled_user_mode:
    pushfq
    pop rax
    mov [rel USER_KERNEL_RFLAGS], rax
    cli
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rel USER_KERNEL_RSP], rsp

    mov rbx, rsp
    and rsp, -16
    call scheduler_activate
    mov rsp, rbx

    push qword 0x1B
    push rsi
    push qword 0x202
    push qword 0x23
    push rdi
    mov ax, 0x1B
    mov ds, ax
    mov es, ax
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor edi, edi
    xor ebp, ebp
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq
