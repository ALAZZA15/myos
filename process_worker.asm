; CPU-bound Ring 3 workload for exercising Pulse process management.
BITS 64

section .text progbits alloc exec nowrite align=16
global process_worker_start

process_worker_start:
    xor rax, rax
.busy_loop:
    inc rax
    jmp .busy_loop
