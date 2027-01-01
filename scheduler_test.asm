; Two copies of this CPU-bound program exercise timer-driven preemption.
BITS 64

section .text progbits alloc exec nowrite align=16
global scheduler_program_start

scheduler_program_start:
    mov ecx, 200000000
.busy_loop:
    dec ecx
    jnz .busy_loop

    mov eax, 1
    mov edi, 1
    lea rsi, [rel done_message]
    mov edx, done_message_end - done_message
    int 0x80

    xor eax, eax
    xor edi, edi
    int 0x80
.halt:
    jmp .halt

section .rodata progbits alloc noexec nowrite align=1
done_message: db "scheduler worker complete", 10
done_message_end:
