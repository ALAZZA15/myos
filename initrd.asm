; Embed the separately linked user executable as a read-only initrd image.
BITS 64

section .rodata.initrd progbits alloc noexec nowrite align=16
global initrd_user_elf_start
global initrd_user_elf_end
global initrd_scheduler_elf_start
global initrd_scheduler_elf_end

initrd_user_elf_start:
    incbin "user-test.elf"
initrd_user_elf_end:

align 16
initrd_scheduler_elf_start:
    incbin "scheduler-test.elf"
initrd_scheduler_elf_end:
