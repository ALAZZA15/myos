CARGO ?= cargo
ASM   := nasm
LD    ?= ld
QEMU  ?= qemu-system-x86_64
PYTHON ?= python3
LIB   := target/x86_64-unknown-none/release/libmyos.a
TEST_DISK := myos-test-disk.img

.PHONY: all iso run run-serial run-storage clean rust

all: myos.bin

rust:
	$(CARGO) build --release

%.o: %.asm
	$(ASM) -f elf64 $< -o $@

user-test.elf: user_test.o userspace.ld
	$(LD) -nostdlib -static -z noexecstack -T userspace.ld -o $@ user_test.o

scheduler-test.o: scheduler_test.asm
	$(ASM) -f elf64 $< -o $@

scheduler-test.elf: scheduler-test.o userspace.ld
	$(LD) -nostdlib -static -z noexecstack -e scheduler_program_start -T userspace.ld -o $@ scheduler-test.o

process-worker.o: process_worker.asm
	$(ASM) -f elf64 $< -o $@

process-worker.elf: process-worker.o userspace.ld
	$(LD) -nostdlib -static -z noexecstack -e process_worker_start -T userspace.ld -o $@ process-worker.o

process-fault.o: process_fault.asm
	$(ASM) -f elf64 $< -o $@

process-fault.elf: process-fault.o userspace.ld
	$(LD) -nostdlib -static -z noexecstack -e process_fault_start -T userspace.ld -o $@ process-fault.o

initrd.o: initrd.asm user-test.elf scheduler-test.elf process-worker.elf process-fault.elf
	$(ASM) -f elf64 initrd.asm -o $@

myos.bin: rust boot.o isr.o userspace.o initrd.o linker.ld
	$(LD) -T linker.ld -nostdlib -static -z noexecstack -o $@ boot.o isr.o userspace.o initrd.o $(LIB)

iso: myos.iso

myos.iso: myos.bin grub.cfg myos-bg.png
	mkdir -p iso/boot/grub
	cp myos.bin iso/boot/myos.bin
	cp grub.cfg myos-bg.png iso/boot/grub/
	grub-mkrescue -o $@ iso

run: myos.iso
	qemu-system-x86_64 -cdrom myos.iso -m 256M -serial stdio

run-serial: myos.iso
	$(QEMU) -cdrom myos.iso -m 256M -display none -serial stdio -no-reboot

$(TEST_DISK): tools/make_qemu_disk.py
	$(PYTHON) tools/make_qemu_disk.py $@

run-storage: myos.iso $(TEST_DISK)
	$(QEMU) -machine q35 -boot order=d -cdrom myos.iso -m 256M -display none -serial stdio -no-reboot \
		-drive if=none,id=myosdisk,file=$(TEST_DISK),format=raw \
		-device ich9-ahci,id=ahci \
		-device ide-hd,drive=myosdisk,bus=ahci.0

clean:
	rm -rf target iso *.o user-test.elf scheduler-test.elf process-worker.elf process-fault.elf myos.bin myos.iso
