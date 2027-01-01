; Deliberately faults in Ring 3 to verify task-local exception recovery.
BITS 64

section .text progbits alloc exec nowrite align=16
global process_fault_start

process_fault_start:
    ud2
