; Ring 3 ELF smoke-test program loaded by src/elf.rs.
BITS 64

section .text progbits alloc exec nowrite align=16
global user_program_start

user_program_start:
    mov eax, 1
    mov edi, 1
    lea rsi, [rel message]
    mov edx, message_end - message
    int 0x80
    sub rsp, 3072

    mov eax, 2
    lea rdi, [rel file_name]
    mov esi, file_name_end - file_name
    lea rdx, [rel file_contents]
    mov ecx, file_contents_end - file_contents
    int 0x80
    test rax, rax
    jnz user_program_error

    mov eax, 3
    lea rdi, [rel file_name]
    mov esi, file_name_end - file_name
    mov rdx, rsp
    mov ecx, 512
    int 0x80
    cmp rax, file_contents_end - file_contents
    jne user_program_error

    mov eax, 1
    mov edi, 1
    mov rsi, rsp
    mov edx, file_contents_end - file_contents
    int 0x80

    mov eax, 5
    mov rdi, rsp
    mov esi, 512
    int 0x80
    test rax, rax
    jz user_program_error

    mov eax, 4
    lea rdi, [rel delete_file_name]
    mov esi, delete_file_name_end - delete_file_name
    int 0x80
    cmp rax, -1
    jne user_program_error

    xor r12d, r12d
pci_enumerate_next:
    mov eax, 6
    mov rdi, rsp
    mov esi, 2
    mov rdx, r12
    int 0x80
    test rax, rax
    js user_program_error
    jz pci_enumerate_done
    cmp word [rsp], 1
    jne user_program_error
    cmp word [rsp + 2], 72
    jne user_program_error
    add r12, rax
    jmp pci_enumerate_next
pci_enumerate_done:
    cmp r12, 0
    je user_program_error
    mov eax, 1
    mov edi, 1
    lea rsi, [rel pci_message]
    mov edx, pci_message_end - pci_message
    int 0x80

    mov eax, 0
    xor edi, edi
    int 0x80

user_program_halt:
    jmp user_program_halt

user_program_error:
    mov eax, 1
    mov edi, 1
    lea rsi, [rel error_message]
    mov edx, error_message_end - error_message
    int 0x80
    mov eax, 0
    mov edi, 1
    int 0x80

section .rodata progbits alloc noexec nowrite align=1
message: db "Hello from MyOS Ring 3 userspace!", 10
message_end:
file_name: db "ring3.txt"
file_name_end:
file_contents: db "Written by a Ring 3 process.", 10
file_contents_end:
delete_file_name: db "tmp.txt"
delete_file_name_end:
pci_message: db "Ring 3 PCI discovery syscall passed.", 10
pci_message_end:
error_message: db "Ring 3 syscall test failed.", 10
error_message_end:
