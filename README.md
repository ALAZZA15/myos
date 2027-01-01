# MyOS (Rust)

Build ditujukan untuk Ubuntu/WSL. Butuh rustup (Rust stable 1.85+), nasm,
GNU ld, grub-mkrescue, grub-pc-bin, xorriso, mtools, dan QEMU.

    sudo apt update
    sudo apt install -y build-essential nasm qemu-system-x86 xorriso mtools grub-pc-bin grub-common
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    . "$HOME/.cargo/env"
    rustup update stable
    rustup target add x86_64-unknown-none
    cargo fmt -- --check
    make iso
    make run

## Status Tahap 1, 1.5, 2, dan 3

- **Tahap 1 — fondasi kernel:** boot Multiboot 1/GRUB, console VGA/serial,
  IDT/exception, PIC, timer, keyboard/mouse PS/2, PMM, VMM, heap, userspace
  Ring 3, syscall, serta loader ELF64 executable dasar tersedia. Program user
  dapat dimuat dari image ELF read-only yang di-embed saat build.
- **Tahap 1.5 — scheduler dan loader ELF:** scheduler round-robin preemptive
  timer dengan kapasitas dua task uji, stack Ring 0 terpisah per task, context
  switch Ring 3, dan pemulihan task saat exit/fault tersedia. Loader hanya
  menerima ELF64 little-endian x86_64 `ET_EXEC` statis, memetakan `PT_LOAD`,
  menolak rentang/overlap/flag W+X yang tidak aman, dan membuat stack user.
  ELF dinamis/interpreter belum didukung. Ini fondasi, belum process manager
  atau ABI userspace stabil. Context switch menyimpan register umum dan frame
  iret; state FPU/SIMD belum disimpan.
- **Tahap 2 — bus dan fondasi driver:** selesai dan telah dikonfirmasi lulus
  oleh pengguna. Implementasi serta batasan saat ini dijelaskan di bawah.

Build image boot:

    make iso
    make run

Di shell serial, jalankan `user-test`, `scheduler-test`,
`user-fault-test`, `user-protection-test`, dan `user-isolation-test`.
Untuk memeriksa fallback PIC:

    qemu-system-x86_64 -cdrom myos.iso -m 256M -cpu qemu64,-apic -serial stdio -no-reboot

Kriteria Tahap 1.5: `user-test` menampilkan
`ELF64 Ring 3 loader and syscall test passed.` dan `scheduler-test` menampilkan
`Round-robin timer preemption passed` dengan jumlah perpindahan lebih dari nol.
Tes fault, proteksi, dan isolasi harus tetap lulus. ELF executable user dibangun
terpisah dengan `userspace.ld`, lalu dimasukkan sebagai image initrd read-only
ke kernel; bukan lagi image kode statis satu halaman.

## Tahap 2: bus dan fondasi driver

PCI menggunakan configuration mechanism #1 pada segment 0, memindai bus 0 dan
bus sekunder dari bridge PCI-PCI. Driver kernel memakai trait `Driver`
(`name`, `matches`, `probe`, `shutdown`) dan registry statis. xAPIC/IOAPIC
dibaca dari ACPI MADT; IRQ yang terdaftar dirutekan lewat IOAPIC, sedangkan
kernel kembali memakai PIC 8259 bila inisialisasi APIC gagal. PIT tetap menjadi
sumber tick 100 Hz.

`DmaBuffer` menyediakan alokasi halaman fisik kontigu dengan batas alamat
perangkat dan mengembalikan halaman saat buffer dilepas. Helper ini belum
dipakai untuk mengirim DMA ke perangkat tertentu. ABI driver Ring 3 versi 1
menyediakan syscall read-only untuk enumerasi PCI; syscall ini tidak memberi
akses MMIO, IRQ, atau DMA. Grant akses tersebut menunggu pemilik proses dan
model kapabilitas driver agar aplikasi Ring 3 tidak dapat meminta akses
perangkat arbitrer.
PIT, keyboard PS/2, mouse PS/2, framebuffer GRUB, dan controller xAPIC
diinisialisasi melalui trait/registry `Driver` yang sama. Belum ada driver PCI
perangkat (misalnya e1000) yang diregistrasikan; `driver-probe` akan melaporkan
jumlah driver platform dan tidak menemukan match PCI.

Build dan tes di QEMU:

    make iso
    make run

Di shell MyOS jalankan `apic-status`, `pci-list`, `dma-test`, `uptime`,
`user-test`, dan `driver-probe`. Kriteria uji tahap ini: APIC aktif (atau
fallback PIC dilaporkan jelas), perangkat QEMU ditemukan, buffer DMA lulus
alokasi/batas/alokasi-bebas, tick timer bergerak, dan `user-test` menampilkan
`Ring 3 PCI discovery syscall passed.` `driver-probe` saat ini melaporkan
tidak ada match PCI karena belum ada driver PCI yang didaftarkan.

## Tahap 3: penyimpanan persisten

Tahap 3 telah diimplementasikan dan diuji di QEMU. Trait `BlockDevice` dan
driver AHCI polling mendukung satu disk SATA, transfer sektor 512 byte, serta
buffer DMA. Pembaca GPT memvalidasi CRC header dan tabel primer, rentang LBA,
serta mencari partisi dengan GUID tipe MyOSFS. GPT cadangan belum digunakan.

Filesystem **MyOS** dapat berjalan di RAM bila partisi/disk tidak tersedia,
atau dimount persisten dari partisi MyOSFS. Format MyOSFS memiliki superblock
dengan CRC, metadata tetap untuk 32 file, dan 32 slot data masing-masing
maksimal 4 KiB; nama file maksimal 32 byte. Data dan metadata file diperiksa
dengan CRC saat mount. Format selalu meminta `YES`; penghapusan melalui shell
dan GUI juga memerlukan konfirmasi. Syscall Ring 3 untuk menghapus file
mengembalikan `EPERM`, karena ABI konfirmasi/kapabilitas userspace belum ada.

### Build dan tes QEMU

Di WSL/Ubuntu:

    cargo fmt -- --check
    make iso
    make run-storage

`run-storage` membuat `myos-test-disk.img` berukuran 64 MiB dengan GPT dan
partisi MyOSFS hanya jika file image belum ada; script menolak menimpa image
yang sudah ada. Di shell MyOS:

    disk-list
    myosfs-format
    # ketik YES hanya untuk partisi image uji yang memang ingin diformat
    write persist.txt survives-reboot
    cat persist.txt

Keluar dari QEMU, jalankan `make run-storage` lagi dengan image yang sama.
Pesan `MyOSFS mounted from persistent AHCI storage.` menunjukkan metadata dan
isi file termuat ulang dan CRC-nya valid; lalu `cat persist.txt` dapat
digunakan untuk memeriksa isinya. Format dan `rm <nama>` harus dibatalkan
apabila jawaban konfirmasi bukan `YES`.

Kriteria uji tahap ini: QEMU mengenali disk SATA, `disk-list` menyatakan GPT
valid dan menemukan partisi MyOSFS, format memerlukan konfirmasi, `write` /
`cat` berhasil, dan mount ulang setelah boot mempertahankan file dengan CRC
valid. Pengujian di sini menggunakan disk virtual QEMU; dukungan hardware SATA
lain belum diverifikasi.

Batasan: AHCI masih polling dan hanya memakai satu port/disk pertama yang
berhasil diinisialisasi; tidak ada hotplug, antrian perintah, atau flush/cache
barrier. MyOSFS fixed-capacity ini belum memiliki journaling atau transaksi
atomik, sehingga mati daya ketika sedang menulis dapat merusak metadata/isi.
Belum ada pembuatan atau penghapusan partisi GPT dari OS.

Sudah tersedia: boot, console VGA/serial, IDT + exception, PIC, timer,
keyboard dan mouse PS/2, PMM (frame allocator), VMM (pemetaan halaman 4 KiB),
heap kernel, shell dasar, framebuffer RGB, VFS, MyOSFS, dan desktop grafis
dengan Terminal serta File Manager. Fondasi userspace Ring 3, TSS, dan syscall
`int 0x80` juga tersedia untuk satu program uji. Boot paging saat ini
menyediakan identity map 1 GiB. Proses uji mendapat page table sendiri, halaman
kode read-only/executable, dan stack writable/non-executable.
PMM membatasi alokasi ke rentang itu; heap kernel saat ini berukuran 16 MiB.

Filesystem bernama **MyOS** tersedia di root VFS: maksimal 32 berkas, 32 byte
per nama, dan 4 KiB per berkas. Penyimpanan berjalan di RAM jika tidak ada
partisi MyOSFS terformat; pada target QEMU storage, file disimpan persisten di
disk AHCI.

Jalankan `make run`, ketik `gui` pada shell serial, lalu tekan Enter. Desktop
menggunakan wallpaper pengguna (`assets/wallpaper.rgb`), tema midnight/cyan,
top bar PMM/disk/status, ikon berwarna, dan floating dock enam aplikasi:
Terminal, Files, Task Manager, Disk Manager, Settings, dan AI Assistant.
Ikon desktop dan dock memakai sprite RGBA berukuran kecil yang diambil dari
lembar ikon `Icon.png` yang diberikan pengguna.
Shortcut keyboard-nya `T`, `F`, `M`, `D`, `S`, dan `A`. Beberapa jendela dapat
tetap terbuka sekaligus; klik jendela yang terlihat memfokuskan z-order,
minimize/close menampilkan jendela berikutnya, dan title bar menyediakan drag,
maximize/restore, serta close. Kontrol dan ikon dock memiliki hover state.
`Esc` menutup jendela aktif atau keluar kembali ke shell jika tidak ada jendela.
Top bar diperbarui berkala dan hanya menampilkan data yang didukung: free PMM
frame/rentang terkelola, estimasi beban CPU dari sampel tick PIT dan waktu
`hlt`, status block device, serta status RTC, jaringan, Bluetooth, dan AI secara
jujur. Estimasi CPU beresolusi rendah, bukan penghitung siklus perangkat keras.
PMM range bukan laporan kapasitas RAM fisik terpasang.

Framebuffer merender satu frame penuh ke backbuffer di RAM lalu menyalinnya
ke framebuffer saat render selesai. Ini menghindari gambar UI yang tersusun
sebagian saat komponen digambar, tetapi bukan page-flip hardware. Framebuffer
32-bit yang diuji adalah QEMU 1024x768; layout kanal BGR yang dilaporkan GRUB
oleh QEMU dinormalisasi agar palet RGB tampil benar.

Terminal desktop mendukung `help`, `ls`, `cat <nama>`, `write <nama> <teks>`,
`rm <nama>`, `clear`, `echo <teks>`, dan `myosfs`. Perintah `rm` meminta
konfirmasi dengan mengetik `YES` pada baris berikutnya. File Manager mendukung
pilih/pratinjau, create, copy (`COPY-<nama>`), rename (nama baru lalu konfirmasi
`Y`/`N`), dan delete dengan dialog konfirmasi. Rename memakai copy lalu delete
dan bukan transaksi atomik. Move belum didukung karena MyOSFS masih memiliki
namespace datar tanpa direktori. Home menampilkan semua berkas; Documents,
Downloads, Music, Pictures, dan Videos adalah filter ekstensi virtual, bukan
direktori yang tersimpan. System (MyOS) menandai berkas sistem yang tidak
dikelola File Manager.

Task Manager memiliki Overview, Processes, Storage, dan AI Analytics. Ia
menampilkan free/allocated PMM frame range dan heap kernel yang tersedia.
Rentang PMM bukan kapasitas RAM fisik terpasang. Overview menampilkan
sparkline dari estimasi CPU tick/idle yang terukur; process table/End Task
belum tersedia karena scheduler saat ini hanya scheduler uji, bukan process
manager. AI Assistant dan AI Analytics menandai model/runtime lokal sebagai
belum berjalan. Disk Manager menampilkan
kapasitas disk AHCI, peta rentang partisi GPT, jumlah/data file MyOSFS, serta
kuota slot file; kuota file bukan ruang kosong partisi. Format meminta
konfirmasi `Y`/`N`; pembuatan/penghapusan partisi belum tersedia. Settings
menampilkan kartu Display, Network, Bluetooth, Driver Packages, dan AI
Permissions serta menyatakan layanan yang belum tersedia.

### Tes GUI

    cargo fmt -- --check
    make iso
    make run

Di shell QEMU jalankan `gui`, lalu periksa wallpaper, status tanpa nilai
rekaan, peluncuran keenam aplikasi dari dock/shortcut, hover/fokus z-order,
drag, minimize, maximize/restore, close-to-reveal, navigasi keyboard di
Terminal/File Manager, serta create/copy/rename file dan dialog delete.
Dengan `make run-storage`, Disk Management juga dapat membaca disk GPT QEMU;
format dari UI harus menampilkan prompt dan batal ketika jawaban `N`.

Kriteria GUI: wallpaper tampil dengan warna sesuai aset, layout tidak
berkedip saat redraw, beberapa jendela dapat diurutkan fokusnya, kontrol dasar
jendela bekerja, sprite ikon transparan tampil tanpa kotak latar, format dan
penghapusan file memerlukan persetujuan, dan metrik/perangkat yang belum punya
backend tetap ditandai tidak tersedia.
Batasan saat ini: RTC dan indikator CPU/network/Bluetooth live belum tersedia.

Uji userspace: `user-test` menjalankan program Ring 3 yang menggunakan syscall
console dan MyOSFS (write, read, list), memastikan syscall delete ditolak
dengan `EPERM`, lalu keluar kembali ke shell.
`user-fault-test` menguji bahwa exception aplikasi menghentikan proses uji,
bukan seluruh kernel. `user-isolation-test` memeriksa bahwa dua address space
tidak berbagi halaman userspace, dan `user-protection-test` memastikan proses
tidak bisa membaca halaman supervisor kernel. Nomor syscall berada di `RAX`,
argumen di `RDI`, `RSI`, `RDX`, `RCX`, dan hasil/error di `RAX`:

| Nomor | Operasi | Argumen |
| --- | --- | --- |
| 0 | keluar | `RDI=status` |
| 1 | tulis console | `RDI=fd(1), RSI=buffer, RDX=panjang` |
| 2 | tulis MyOSFS | `RDI=nama, RSI=panjang nama, RDX=data, RCX=panjang data` |
| 3 | baca MyOSFS | `RDI=nama, RSI=panjang nama, RDX=tujuan, RCX=kapasitas` |
| 4 | hapus MyOSFS (ditolak `EPERM`) | `RDI=nama, RSI=panjang nama` |
| 5 | daftar MyOSFS | `RDI=buffer, RSI=kapasitas` |
| 6 | enumerasi PCI ABI v1 | `RDI=buffer, RSI=kapasitas (maks. 64), RDX=offset` |

Syscall 6 mengembalikan jumlah record yang ditulis; panggil lagi dengan
`offset` ditambah jumlah hasil hingga kembali 0. Setiap `PciDeviceInfo`
berukuran 72 byte dan membawa versi ABI serta PCI ID, class, BAR, dan IRQ.
Error dikembalikan sebagai nilai negatif. Enumerasi tidak memberikan hak
untuk memetakan BAR atau mengendalikan perangkat.

Ini masih fondasi/demo: scheduler memiliki kapasitas dua task dan diuji dengan
program CPU-bound; belum tersedia process manager, runtime/API Rust userspace
yang stabil, atau dukungan program pihak ketiga. Karena itu, agent AI belum
aman dijalankan sebagai aplikasi umum. Tahap 4 (USB) belum dimulai; lanjutkan
hanya setelah pengguna mengonfirmasi Tahap 3 lulus.

Perintah pengujian shell: `pmm-test`, `heap-test`, `user-test`,
`user-fault-test`, `user-isolation-test`, `user-protection-test`,
`scheduler-test`, `apic-status`, `pci-list`, `driver-probe`, `dma-test`,
`disk-list`, dan `myosfs-status`.
