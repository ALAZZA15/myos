//! Desktop grafis dengan terminal dan file manager MyOS.
mod layout;
mod types;

use crate::{
    framebuffer::{self, Framebuffer},
    gpt, keyboard, mouse,
    myosfs::{MAX_FILE_SIZE, MAX_FILES},
    vfs::{self, FsError},
};
use alloc::vec::Vec;
use layout::{app_menu_app_at, desktop_app_at, dock_app_at, dock_geometry};
use types::{App, LayoutPreset};

const WALLPAPER_WIDTH: usize = 768;
const WALLPAPER_HEIGHT: usize = 576;
const WALLPAPER: &[u8] = include_bytes!("../../assets/wallpaper.rgb");
const ICON_WIDTH: usize = 40;
const ICON_HEIGHT: usize = 36;
const HISTORY_LINES: usize = 16;
const LINE_CAPACITY: usize = 96;
const PREVIEW_CAPACITY: usize = 512;
const CPU_HISTORY_LEN: usize = 48;
const TOPBAR_HEIGHT: usize = 48;
const DOCK_HEIGHT: usize = 72;

const COLOR_BG: (u8, u8, u8) = (15, 23, 42);
const COLOR_PANEL: (u8, u8, u8) = (30, 41, 59);
const COLOR_PANEL_LIGHT: (u8, u8, u8) = (51, 65, 85);
const COLOR_TEXT: (u8, u8, u8) = (248, 250, 252);
const COLOR_MUTED: (u8, u8, u8) = (148, 163, 184);
const COLOR_ACCENT: (u8, u8, u8) = (56, 189, 248);
const APP_MENU_BUTTON_X: usize = 144;
const APP_MENU_BUTTON_WIDTH: usize = 54;

#[derive(Clone, Copy)]
enum PartitionAction {
    Create,
    Delete(u32),
}

fn app_name(app: App) -> &'static str {
    match app {
        App::Terminal => "PROMPT",
        App::Files => "VAULT",
        App::Tasks => "PULSE",
        App::Disks => "SECTORS",
        App::Settings => "TUNER",
        App::Ai => "EZAGENT",
    }
}

const DESKTOP_APPS: [App; 6] = [
    App::Terminal,
    App::Files,
    App::Tasks,
    App::Disks,
    App::Settings,
    App::Ai,
];

fn app_icon(app: App) -> &'static [u8] {
    match app {
        App::Terminal => include_bytes!("../../assets/terminal.rgba"),
        App::Files => include_bytes!("../../assets/files.rgba"),
        App::Tasks => include_bytes!("../../assets/tasks.rgba"),
        App::Disks => include_bytes!("../../assets/disks.rgba"),
        App::Settings => include_bytes!("../../assets/settings.rgba"),
        App::Ai => include_bytes!("../../assets/ai.rgba"),
    }
}

#[derive(Clone, Copy)]
struct WindowBounds {
    x: i32,
    y: i32,
    width: usize,
    height: usize,
    normal_x: i32,
    normal_y: i32,
    normal_width: usize,
    normal_height: usize,
    maximized: bool,
}

#[derive(Clone, Copy)]
struct FileEntry {
    name: [u8; 32],
    name_len: usize,
    size: usize,
}

impl FileEntry {
    const EMPTY: Self = Self {
        name: [0; 32],
        name_len: 0,
        size: 0,
    };

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).expect("MyOSFS names are valid UTF-8")
    }
}

struct Terminal {
    lines: [[u8; LINE_CAPACITY]; HISTORY_LINES],
    lengths: [usize; HISTORY_LINES],
    first: usize,
    count: usize,
    input: [u8; LINE_CAPACITY],
    input_len: usize,
    pending_delete: [u8; 32],
    pending_delete_len: usize,
}

impl Terminal {
    fn new() -> Self {
        let mut terminal = Self {
            lines: [[0; LINE_CAPACITY]; HISTORY_LINES],
            lengths: [0; HISTORY_LINES],
            first: 0,
            count: 0,
            input: [0; LINE_CAPACITY],
            input_len: 0,
            pending_delete: [0; 32],
            pending_delete_len: 0,
        };
        terminal.push_line("MyOS Terminal");
        terminal.push_line("Type help for commands.");
        terminal
    }

    fn push_line(&mut self, text: &str) {
        if text.is_empty() {
            self.append_line(&[]);
            return;
        }
        let bytes = text.as_bytes();
        let mut start = 0;
        while start < bytes.len() {
            let mut end = (start + LINE_CAPACITY).min(bytes.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.append_line(&bytes[start..end]);
            start = end;
        }
    }

    fn push_text(&mut self, text: &str) {
        for line in text.split('\n') {
            self.push_line(line);
        }
    }

    fn append_line(&mut self, text: &[u8]) {
        let index = if self.count < HISTORY_LINES {
            let index = (self.first + self.count) % HISTORY_LINES;
            self.count += 1;
            index
        } else {
            let index = self.first;
            self.first = (self.first + 1) % HISTORY_LINES;
            index
        };
        self.lines[index].fill(0);
        let length = text.len().min(LINE_CAPACITY);
        self.lines[index][..length].copy_from_slice(&text[..length]);
        self.lengths[index] = length;
    }

    fn clear(&mut self) {
        self.lines = [[0; LINE_CAPACITY]; HISTORY_LINES];
        self.lengths = [0; HISTORY_LINES];
        self.first = 0;
        self.count = 0;
    }

    fn execute(&mut self) {
        let mut command_bytes = [0; LINE_CAPACITY];
        let command_len = self.input_len;
        command_bytes[..command_len].copy_from_slice(&self.input[..command_len]);
        self.input_len = 0;

        let line = core::str::from_utf8(&command_bytes[..command_len])
            .expect("desktop terminal input accepts ASCII only");
        self.push_line(line);
        if self.pending_delete_len != 0 {
            let name_len = self.pending_delete_len;
            let name = core::str::from_utf8(&self.pending_delete[..name_len])
                .expect("pending deletion name was copied from a UTF-8 path");
            if line == "YES" {
                match vfs::delete(name) {
                    Ok(()) => self.push_line("file deleted"),
                    Err(error) => self.push_line(fs_error_text(error)),
                }
            } else {
                self.push_line("deletion cancelled");
            }
            self.pending_delete_len = 0;
            self.pending_delete.fill(0);
            return;
        }
        let (command, argument) = line.split_once(' ').unwrap_or((line, ""));

        match command {
            "" => {}
            "help" => self.push_line("help ls cat write rm exec clear myosfs"),
            "clear" => self.clear(),
            "echo" => self.push_text(argument),
            "myosfs" => self.push_line(vfs::FILESYSTEM_NAME),
            "ls" => vfs::list(|name, _| self.push_line(name)),
            "cat" => {
                let mut contents = match file_buffer() {
                    Ok(contents) => contents,
                    Err(error) => {
                        self.push_line(fs_error_text(error));
                        return;
                    }
                };
                match vfs::read(argument, &mut contents) {
                    Ok(size) => match core::str::from_utf8(&contents[..size]) {
                        Ok(text) => self.push_text(text),
                        Err(_) => self.push_line("binary file"),
                    },
                    Err(error) => self.push_line(fs_error_text(error)),
                }
            }
            "write" => match argument.split_once(' ') {
                Some((name, contents)) => match vfs::write(name, contents.as_bytes()) {
                    Ok(()) => self.push_line("file saved"),
                    Err(error) => self.push_line(fs_error_text(error)),
                },
                None => self.push_line("usage: write <name> <text>"),
            },
            "rm" if !argument.is_empty() && argument.len() <= self.pending_delete.len() => {
                self.pending_delete[..argument.len()].copy_from_slice(argument.as_bytes());
                self.pending_delete_len = argument.len();
                self.push_line("type YES on the next line to confirm deletion");
            }
            "rm" => self.push_line("usage: rm <name>"),
            "exec" if argument.is_empty() => {
                self.push_line("usage: exec <initrd-name-or-elf-file>")
            }
            "exec" => match crate::user::builtin_process_image(argument) {
                Ok(Some(image)) => start_terminal_process(self, argument, image),
                Ok(None) => {
                    let mut contents = match file_buffer() {
                        Ok(contents) => contents,
                        Err(error) => {
                            self.push_line(fs_error_text(error));
                            return;
                        }
                    };
                    match vfs::read(argument, &mut contents) {
                        Ok(size) => start_terminal_process(self, argument, &contents[..size]),
                        Err(error) => self.push_line(fs_error_text(error)),
                    }
                }
                Err(error) => self.push_line(error),
            },
            _ => self.push_line("unknown command"),
        }
    }
}

fn start_terminal_process(terminal: &mut Terminal, name: &str, image: &[u8]) {
    match crate::scheduler::spawn_elf(name, image) {
        Ok(_) => terminal.push_line("process started; inspect Pulse > Processes"),
        Err(error) => terminal.push_line(error),
    }
}

struct FilesApp {
    location: usize,
    selected: [u8; 32],
    selected_len: usize,
    preview: [u8; PREVIEW_CAPACITY],
    preview_len: usize,
    binary: bool,
    message: &'static str,
    pending_delete: [u8; 32],
    pending_delete_len: usize,
    rename_mode: bool,
    rename_input: [u8; 32],
    rename_input_len: usize,
    rename_target: [u8; 32],
    rename_target_len: usize,
}

impl FilesApp {
    fn new() -> Self {
        Self {
            location: 0,
            selected: [0; 32],
            selected_len: 0,
            preview: [0; PREVIEW_CAPACITY],
            preview_len: 0,
            binary: false,
            message: "",
            pending_delete: [0; 32],
            pending_delete_len: 0,
            rename_mode: false,
            rename_input: [0; 32],
            rename_input_len: 0,
            rename_target: [0; 32],
            rename_target_len: 0,
        }
    }

    fn selected_name(&self) -> Option<&str> {
        if self.selected_len == 0 {
            None
        } else {
            Some(
                core::str::from_utf8(&self.selected[..self.selected_len])
                    .expect("MyOSFS names are valid UTF-8"),
            )
        }
    }

    fn select(&mut self, name: &str) {
        self.selected.fill(0);
        self.selected_len = name.len().min(self.selected.len());
        self.selected[..self.selected_len].copy_from_slice(&name.as_bytes()[..self.selected_len]);
        self.preview.fill(0);
        self.preview_len = 0;
        self.binary = false;
        self.message = "";

        let mut contents = match file_buffer() {
            Ok(contents) => contents,
            Err(error) => {
                self.message = fs_error_text(error);
                return;
            }
        };
        match vfs::read(name, &mut contents) {
            Ok(size) => match core::str::from_utf8(&contents[..size]) {
                Ok(text) => {
                    let mut preview_len = text.len().min(PREVIEW_CAPACITY);
                    while !text.is_char_boundary(preview_len) {
                        preview_len -= 1;
                    }
                    self.preview[..preview_len].copy_from_slice(&contents[..preview_len]);
                    self.preview_len = preview_len;
                    if preview_len < size {
                        self.message = "PREVIEW TRUNCATED";
                    }
                }
                Err(_) => self.binary = true,
            },
            Err(_) => self.message = "FILE UNAVAILABLE",
        }
    }

    fn create_file(&mut self) {
        for name in [
            "NEWFILE.TXT",
            "NEW1.TXT",
            "NEW2.TXT",
            "NEW3.TXT",
            "NEW4.TXT",
        ] {
            if !file_exists(name) {
                match vfs::write(name, b"") {
                    Ok(()) => {
                        self.select(name);
                        self.message = "FILE CREATED";
                        return;
                    }
                    Err(error) => {
                        self.message = fs_error_text(error);
                        return;
                    }
                }
            }
        }
        self.message = "NO FREE NAME";
    }

    fn delete_file(&mut self) {
        let (name_len, name_copy) = match self.selected_name() {
            Some(name) => {
                let mut copy = [0; 32];
                copy[..name.len()].copy_from_slice(name.as_bytes());
                (name.len(), copy)
            }
            None => {
                self.message = "SELECT A FILE";
                return;
            }
        };
        self.pending_delete = name_copy;
        self.pending_delete_len = name_len;
        self.message = "PRESS Y TO CONFIRM, N TO CANCEL";
    }

    fn copy_file(&mut self) {
        let Some(source) = self.selected_name() else {
            self.message = "SELECT A FILE";
            return;
        };
        let mut contents = match file_buffer() {
            Ok(contents) => contents,
            Err(error) => {
                self.message = fs_error_text(error);
                return;
            }
        };
        let size = match vfs::read(source, &mut contents) {
            Ok(size) => size,
            Err(error) => {
                self.message = fs_error_text(error);
                return;
            }
        };
        let mut candidate = [0; 32];
        let prefix = b"COPY-";
        let name_bytes = source.as_bytes();
        let copy_len = name_bytes.len().min(candidate.len() - prefix.len());
        candidate[..prefix.len()].copy_from_slice(prefix);
        candidate[prefix.len()..prefix.len() + copy_len].copy_from_slice(&name_bytes[..copy_len]);
        let candidate_len = prefix.len() + copy_len;
        let candidate_name = core::str::from_utf8(&candidate[..candidate_len])
            .expect("copy name is assembled from UTF-8 bytes");
        if file_exists(candidate_name) {
            self.message = "COPY NAME ALREADY EXISTS";
            return;
        }
        match vfs::write(candidate_name, &contents[..size]) {
            Ok(()) => {
                self.select(candidate_name);
                self.message = "FILE COPIED";
            }
            Err(error) => self.message = fs_error_text(error),
        }
    }

    fn begin_rename(&mut self) {
        if self.selected_name().is_none() {
            self.message = "SELECT A FILE";
            return;
        }
        self.rename_input.fill(0);
        self.rename_input_len = 0;
        self.rename_mode = true;
        self.message = "TYPE A NEW NAME, THEN PRESS ENTER";
    }

    fn finish_rename_input(&mut self) {
        self.rename_mode = false;
        let Some(source) = self.selected_name() else {
            self.message = "SELECT A FILE";
            return;
        };
        if self.rename_input_len == 0 {
            self.message = "RENAME CANCELLED";
            return;
        }
        let target = core::str::from_utf8(&self.rename_input[..self.rename_input_len])
            .expect("rename input accepts ASCII");
        if target == source || target == "." || target == ".." {
            self.message = "INVALID OR UNCHANGED NAME";
            return;
        }
        if file_exists(target) {
            self.message = "TARGET NAME ALREADY EXISTS";
            return;
        }
        self.rename_target.fill(0);
        self.rename_target[..self.rename_input_len]
            .copy_from_slice(&self.rename_input[..self.rename_input_len]);
        self.rename_target_len = self.rename_input_len;
        self.pending_delete.fill(0);
        self.pending_delete[..self.selected_len]
            .copy_from_slice(&self.selected[..self.selected_len]);
        self.pending_delete_len = self.selected_len;
        self.rename_input.fill(0);
        self.rename_input_len = 0;
        self.message = "CONFIRM RENAME WITH Y, CANCEL WITH N";
    }

    fn confirm_rename(&mut self) {
        let old_name = core::str::from_utf8(&self.pending_delete[..self.pending_delete_len])
            .expect("pending rename source is UTF-8");
        let new_name = core::str::from_utf8(&self.rename_target[..self.rename_target_len])
            .expect("pending rename target accepts ASCII");
        let mut contents = match file_buffer() {
            Ok(contents) => contents,
            Err(error) => {
                self.message = fs_error_text(error);
                self.clear_pending_rename();
                return;
            }
        };
        let size = match vfs::read(old_name, &mut contents) {
            Ok(size) => size,
            Err(error) => {
                self.message = fs_error_text(error);
                self.clear_pending_rename();
                return;
            }
        };
        if let Err(error) = vfs::write(new_name, &contents[..size]) {
            self.message = fs_error_text(error);
            self.clear_pending_rename();
            return;
        }
        if let Err(error) = vfs::delete(old_name) {
            self.message = match vfs::delete(new_name) {
                Ok(()) => fs_error_text(error),
                Err(cleanup_error) => fs_error_text(cleanup_error),
            };
            self.clear_pending_rename();
            return;
        }
        self.selected.fill(0);
        self.selected[..self.rename_target_len]
            .copy_from_slice(&self.rename_target[..self.rename_target_len]);
        self.selected_len = self.rename_target_len;
        self.preview_len = size.min(PREVIEW_CAPACITY);
        self.preview[..self.preview_len].copy_from_slice(&contents[..self.preview_len]);
        self.binary = core::str::from_utf8(&contents[..size]).is_err();
        self.message = "FILE RENAMED";
        self.clear_pending_rename();
    }

    fn clear_pending_rename(&mut self) {
        self.pending_delete.fill(0);
        self.pending_delete_len = 0;
        self.rename_target.fill(0);
        self.rename_target_len = 0;
    }

    fn confirm_delete(&mut self, confirm: bool) {
        if self.pending_delete_len == 0 {
            return;
        }
        if self.rename_target_len != 0 {
            if confirm {
                self.confirm_rename();
            } else {
                self.clear_pending_rename();
                self.message = "RENAME CANCELLED";
            }
            return;
        }
        let name_len = self.pending_delete_len;
        let name_copy = self.pending_delete;
        let name = core::str::from_utf8(&name_copy[..name_len])
            .expect("pending deletion name was copied from a UTF-8 path");
        self.pending_delete.fill(0);
        self.pending_delete_len = 0;
        if !confirm {
            self.message = "DELETE CANCELLED";
            return;
        }
        match vfs::delete(name) {
            Ok(()) => {
                if self.selected_name() == Some(name) {
                    self.selected_len = 0;
                    self.preview_len = 0;
                }
                self.message = "FILE DELETED";
            }
            Err(error) => self.message = fs_error_text(error),
        }
    }
}

struct Desktop {
    app: Option<App>,
    window_order: [Option<App>; 6],
    window_count: usize,
    saved_windows: [Option<WindowBounds>; 6],
    window_x: i32,
    window_y: i32,
    window_width: usize,
    window_height: usize,
    normal_x: i32,
    normal_y: i32,
    normal_width: usize,
    normal_height: usize,
    maximized: bool,
    pending_format: bool,
    pending_partition_action: Option<PartitionAction>,
    selected_partition: Option<u32>,
    drag_offset: Option<(i32, i32)>,
    terminal: Terminal,
    files: FilesApp,
    task_tab: usize,
    layout_preset: LayoutPreset,
    app_menu_open: bool,
    pending_end_task: Option<u32>,
    task_message: &'static str,
    cpu_last_tick: u64,
    cpu_last_idle: u64,
    cpu_usage: Option<u8>,
    cpu_history: [u8; CPU_HISTORY_LEN],
    cpu_sample_count: usize,
    cpu_next_sample: usize,
}

impl Desktop {
    fn new(width: usize, height: usize) -> Self {
        let window_width = (width * 4 / 5).clamp(280, 900).min(width - 20);
        let window_height = (height * 4 / 5).clamp(220, 640).min(height - 112);
        let window_x = ((width - window_width) / 2) as i32;
        let window_y = ((height - window_height) / 2) as i32;
        Self {
            app: None,
            window_order: [None; 6],
            window_count: 0,
            saved_windows: [None; 6],
            window_x,
            window_y,
            window_width,
            window_height,
            normal_x: window_x,
            normal_y: window_y,
            normal_width: window_width,
            normal_height: window_height,
            maximized: false,
            pending_format: false,
            pending_partition_action: None,
            selected_partition: None,
            drag_offset: None,
            terminal: Terminal::new(),
            files: FilesApp::new(),
            task_tab: 0,
            layout_preset: LayoutPreset::ModernDock,
            app_menu_open: false,
            pending_end_task: None,
            task_message: "SELECT A PROCESS TO END",
            cpu_last_tick: crate::timer::ticks(),
            cpu_last_idle: crate::interrupts::idle_ticks(),
            cpu_usage: None,
            cpu_history: [0; CPU_HISTORY_LEN],
            cpu_sample_count: 0,
            cpu_next_sample: 0,
        }
    }

    fn sample_cpu(&mut self) {
        let now = crate::timer::ticks();
        let idle = crate::interrupts::idle_ticks();
        let elapsed = now.wrapping_sub(self.cpu_last_tick);
        if elapsed < 10 {
            return;
        }
        let idle_elapsed = idle.wrapping_sub(self.cpu_last_idle).min(elapsed);
        let usage = (elapsed.saturating_sub(idle_elapsed).saturating_mul(100) / elapsed) as u8;
        self.cpu_last_tick = now;
        self.cpu_last_idle = idle;
        self.cpu_usage = Some(usage.min(100));
        self.cpu_history[self.cpu_next_sample] = usage.min(100);
        self.cpu_next_sample = (self.cpu_next_sample + 1) % CPU_HISTORY_LEN;
        self.cpu_sample_count = (self.cpu_sample_count + 1).min(CPU_HISTORY_LEN);
    }

    fn open(&mut self, app: App, width: usize, height: usize) {
        self.app_menu_open = false;
        if let Some(current) = self.app {
            self.saved_windows[current.index()] = Some(self.window_bounds());
        }
        let was_open = self.window_order[..self.window_count]
            .iter()
            .position(|window| *window == Some(app));
        if let Some(index) = was_open {
            for position in index..self.window_count - 1 {
                self.window_order[position] = self.window_order[position + 1];
            }
            self.window_count -= 1;
        }

        self.app = Some(app);
        if let Some(bounds) = self.saved_windows[app.index()] {
            self.apply_bounds(bounds);
        } else {
            self.maximized = false;
            self.normal_width = (width * 4 / 5).clamp(280, 900).min(width - 20);
            self.normal_height = (height * 4 / 5).clamp(220, 640).min(height - 112);
            let cascade = (self.window_count as i32 * 24).min(72);
            self.normal_x = (((width - self.normal_width) / 2) as i32 + cascade)
                .min((width - self.normal_width) as i32);
            self.normal_y = (((height - self.normal_height) / 2) as i32 + cascade)
                .min((height - self.dock_height() - self.normal_height) as i32);
            self.window_x = self.normal_x;
            self.window_y = self.normal_y;
            self.window_width = self.normal_width;
            self.window_height = self.normal_height;
        }
        self.window_order[self.window_count] = Some(app);
        self.window_count += 1;
        self.pending_format = false;
        self.pending_partition_action = None;
        self.selected_partition = None;
        self.drag_offset = None;
        self.save_active_bounds();
        if app == App::Files && was_open.is_none() {
            let mut entries = [FileEntry::EMPTY; MAX_FILES];
            if collect_files(&mut entries) > 0 {
                self.files.select(entries[0].name());
            } else {
                self.files.selected_len = 0;
                self.files.preview_len = 0;
            }
        }
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds {
            x: self.window_x,
            y: self.window_y,
            width: self.window_width,
            height: self.window_height,
            normal_x: self.normal_x,
            normal_y: self.normal_y,
            normal_width: self.normal_width,
            normal_height: self.normal_height,
            maximized: self.maximized,
        }
    }

    fn apply_bounds(&mut self, bounds: WindowBounds) {
        self.window_x = bounds.x;
        self.window_y = bounds.y;
        self.window_width = bounds.width;
        self.window_height = bounds.height;
        self.normal_x = bounds.normal_x;
        self.normal_y = bounds.normal_y;
        self.normal_width = bounds.normal_width;
        self.normal_height = bounds.normal_height;
        self.maximized = bounds.maximized;
    }

    fn save_active_bounds(&mut self) {
        if let Some(app) = self.app {
            self.saved_windows[app.index()] = Some(self.window_bounds());
        }
    }

    fn is_open(&self, app: App) -> bool {
        self.window_order[..self.window_count].contains(&Some(app))
    }

    fn dock_height(&self) -> usize {
        match self.layout_preset {
            LayoutPreset::ModernDock => DOCK_HEIGHT,
            LayoutPreset::ClassicPanel => 44,
        }
    }

    fn close_active(&mut self, minimize: bool) {
        let Some(app) = self.app else {
            return;
        };
        self.save_active_bounds();
        if let Some(index) = self.window_order[..self.window_count]
            .iter()
            .position(|window| *window == Some(app))
        {
            for position in index..self.window_count - 1 {
                self.window_order[position] = self.window_order[position + 1];
            }
            self.window_count -= 1;
            self.window_order[self.window_count] = None;
        }
        if !minimize {
            self.saved_windows[app.index()] = None;
        }
        self.pending_format = false;
        self.pending_partition_action = None;
        self.drag_offset = None;
        self.app = self.window_order[..self.window_count]
            .last()
            .copied()
            .flatten();
        if let Some(active) = self.app {
            if let Some(bounds) = self.saved_windows[active.index()] {
                self.apply_bounds(bounds);
            }
        }
    }

    fn toggle_maximize(&mut self, width: usize, height: usize) {
        if self.maximized {
            self.window_x = self.normal_x;
            self.window_y = self.normal_y;
            self.window_width = self.normal_width;
            self.window_height = self.normal_height;
            self.maximized = false;
        } else {
            self.normal_x = self.window_x;
            self.normal_y = self.window_y;
            self.normal_width = self.window_width;
            self.normal_height = self.window_height;
            self.window_x = 12;
            self.window_y = TOPBAR_HEIGHT as i32 + 8;
            self.window_width = width.saturating_sub(24);
            self.window_height = height.saturating_sub(TOPBAR_HEIGHT + self.dock_height() + 16);
            self.maximized = true;
        }
        self.save_active_bounds();
    }
}

pub fn run() -> Result<(), &'static str> {
    let Some((width, height)) = framebuffer::dimensions() else {
        return Err("framebuffer tidak tersedia");
    };
    if width < 320 || height < 240 {
        return Err("resolusi minimal GUI adalah 320x240");
    }

    let mut desktop = Desktop::new(width, height);
    let mut previous_mouse = mouse::state();
    let mut last_refresh_tick = crate::timer::ticks();
    redraw(&desktop, previous_mouse);

    loop {
        let current_mouse = mouse::state();
        let moved = current_mouse.x != previous_mouse.x || current_mouse.y != previous_mouse.y;
        let left_pressed = current_mouse.buttons & 1 != 0 && previous_mouse.buttons & 1 == 0;
        let now = crate::timer::ticks();
        let refresh_interval = if desktop.app.is_some() { 25 } else { 100 };
        let mut needs_redraw = now.wrapping_sub(last_refresh_tick) >= refresh_interval;
        if needs_redraw {
            last_refresh_tick = now;
            desktop.sample_cpu();
        }

        if left_pressed {
            needs_redraw |= handle_click(&mut desktop, current_mouse, width, height);
        }
        if current_mouse.buttons & 1 != 0 {
            needs_redraw |= move_window(&mut desktop, current_mouse, width, height);
        } else {
            desktop.drag_offset = None;
        }

        if let Some(key) = keyboard::try_read_char() {
            match key {
                0x1B if desktop.app_menu_open => {
                    desktop.app_menu_open = false;
                    needs_redraw = true;
                }
                0x1B if desktop.app == Some(App::Tasks) && desktop.pending_end_task.is_some() => {
                    confirm_end_task(&mut desktop, false);
                    needs_redraw = true;
                }
                0x1B if desktop.app == Some(App::Files) && desktop.files.rename_mode => {
                    let _ = handle_files_key(&mut desktop.files, 0x1B);
                    needs_redraw = true;
                }
                0x1B if desktop.app.is_some() => {
                    desktop.close_active(false);
                    needs_redraw = true;
                }
                0x1B => {
                    framebuffer::with(|screen| {
                        screen.fill(COLOR_BG);
                        screen.draw_text_scaled(20, 20, "MYOS SHELL", COLOR_TEXT, 2);
                        screen.draw_text(20, 44, "USE SERIAL OR RUN TERMINAL", COLOR_MUTED);
                    });
                    return Ok(());
                }
                character if desktop.app == Some(App::Terminal) => {
                    let max_input = desktop.window_width.saturating_sub(110) / 12;
                    needs_redraw |= handle_terminal_key(
                        &mut desktop.terminal,
                        character,
                        max_input.min(LINE_CAPACITY),
                    );
                }
                character if desktop.app == Some(App::Files) && desktop.files.rename_mode => {
                    needs_redraw |= handle_files_key(&mut desktop.files, character);
                }
                b't' | b'T' if desktop.app.is_none() => {
                    desktop.open(App::Terminal, width, height);
                    needs_redraw = true;
                }
                b'f' | b'F' if desktop.app.is_none() => {
                    desktop.open(App::Files, width, height);
                    needs_redraw = true;
                }
                b'm' | b'M' if desktop.app.is_none() => {
                    desktop.open(App::Tasks, width, height);
                    needs_redraw = true;
                }
                b'd' | b'D' if desktop.app.is_none() => {
                    desktop.open(App::Disks, width, height);
                    needs_redraw = true;
                }
                b's' | b'S' if desktop.app.is_none() => {
                    desktop.open(App::Settings, width, height);
                    needs_redraw = true;
                }
                b'a' | b'A' if desktop.app.is_none() => {
                    desktop.open(App::Ai, width, height);
                    needs_redraw = true;
                }
                b'y' | b'Y'
                    if desktop.app == Some(App::Tasks) && desktop.pending_end_task.is_some() =>
                {
                    confirm_end_task(&mut desktop, true);
                    needs_redraw = true;
                }
                b'n' | b'N'
                    if desktop.app == Some(App::Tasks) && desktop.pending_end_task.is_some() =>
                {
                    confirm_end_task(&mut desktop, false);
                    needs_redraw = true;
                }
                b'y' | b'Y' if desktop.app == Some(App::Disks) && desktop.pending_format => {
                    confirm_format(&mut desktop, true);
                    needs_redraw = true;
                }
                b'n' | b'N' if desktop.app == Some(App::Disks) && desktop.pending_format => {
                    confirm_format(&mut desktop, false);
                    needs_redraw = true;
                }
                b'y' | b'Y'
                    if desktop.app == Some(App::Disks)
                        && desktop.pending_partition_action.is_some() =>
                {
                    confirm_partition_action(&mut desktop, true);
                    needs_redraw = true;
                }
                b'n' | b'N'
                    if desktop.app == Some(App::Disks)
                        && desktop.pending_partition_action.is_some() =>
                {
                    confirm_partition_action(&mut desktop, false);
                    needs_redraw = true;
                }
                b'y' | b'Y'
                    if desktop.app == Some(App::Files) && desktop.files.pending_delete_len != 0 =>
                {
                    desktop.files.confirm_delete(true);
                    needs_redraw = true;
                }
                b'n' | b'N'
                    if desktop.app == Some(App::Files) && desktop.files.pending_delete_len != 0 =>
                {
                    desktop.files.confirm_delete(false);
                    needs_redraw = true;
                }
                b'n' | b'N' if desktop.app == Some(App::Files) => {
                    desktop.files.create_file();
                    needs_redraw = true;
                }
                b'd' | b'D' if desktop.app == Some(App::Files) => {
                    desktop.files.delete_file();
                    needs_redraw = true;
                }
                character if desktop.app == Some(App::Files) => {
                    needs_redraw |= handle_files_key(&mut desktop.files, character);
                }
                _ => {}
            }
        }

        if needs_redraw {
            redraw(&desktop, current_mouse);
        } else if moved {
            if hover_sensitive(&desktop, previous_mouse, height)
                || hover_sensitive(&desktop, current_mouse, height)
            {
                redraw(&desktop, current_mouse);
            } else {
                framebuffer::with(|screen| {
                    toggle_cursor(screen, previous_mouse.x, previous_mouse.y);
                    toggle_cursor(screen, current_mouse.x, current_mouse.y);
                });
            }
        }
        previous_mouse = current_mouse;
        crate::interrupts::wait();
    }
}

fn hover_sensitive(desktop: &Desktop, mouse: mouse::MouseState, height: usize) -> bool {
    if (8..36).contains(&mouse.y)
        && (APP_MENU_BUTTON_X as i32..(APP_MENU_BUTTON_X + APP_MENU_BUTTON_WIDTH) as i32)
            .contains(&mouse.x)
    {
        return true;
    }
    if desktop.app_menu_open && app_menu_app_at(mouse.x, mouse.y).is_some() {
        return true;
    }
    let dock_height = match desktop.layout_preset {
        LayoutPreset::ModernDock => DOCK_HEIGHT,
        LayoutPreset::ClassicPanel => 44,
    };
    if mouse.y >= height as i32 - dock_height as i32 {
        return true;
    }
    let Some(app) = desktop.app else {
        return desktop_app_at(mouse.x, mouse.y).is_some();
    };
    let top = desktop.window_y;
    if mouse.y >= top && mouse.y < top + 42 {
        return true;
    }
    match app {
        App::Files => {
            (mouse.y >= top + 48 && mouse.y < top + 82)
                || (mouse.x >= desktop.window_x + 10
                    && mouse.x < desktop.window_x + 150
                    && mouse.y >= top + 74
                    && mouse.y < top + 74 + 7 * 30)
        }
        App::Tasks => {
            mouse.x >= desktop.window_x + 10
                && mouse.x < desktop.window_x + 140
                && mouse.y >= top + 74
                && mouse.y < top + 74 + 4 * 38
        }
        _ => false,
    }
}

fn handle_terminal_key(terminal: &mut Terminal, key: u8, max_input: usize) -> bool {
    match key {
        b'\n' => {
            terminal.execute();
            true
        }
        8 if terminal.input_len > 0 => {
            terminal.input_len -= 1;
            true
        }
        character @ 0x20..=0x7E if terminal.input_len < max_input => {
            terminal.input[terminal.input_len] = character;
            terminal.input_len += 1;
            true
        }
        _ => false,
    }
}

fn handle_files_key(files: &mut FilesApp, key: u8) -> bool {
    if files.rename_mode {
        match key {
            0x1B => {
                files.rename_mode = false;
                files.rename_input.fill(0);
                files.rename_input_len = 0;
                files.message = "RENAME CANCELLED";
                true
            }
            b'\n' => {
                files.finish_rename_input();
                true
            }
            8 if files.rename_input_len != 0 => {
                files.rename_input_len -= 1;
                files.rename_input[files.rename_input_len] = 0;
                true
            }
            byte @ (b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'_' | b'-')
                if files.rename_input_len < files.rename_input.len() =>
            {
                files.rename_input[files.rename_input_len] = byte;
                files.rename_input_len += 1;
                true
            }
            _ => false,
        }
    } else {
        false
    }
}

fn handle_click(
    desktop: &mut Desktop,
    mouse: mouse::MouseState,
    width: usize,
    height: usize,
) -> bool {
    let x = mouse.x;
    let y = mouse.y;
    if (8..36).contains(&y)
        && (APP_MENU_BUTTON_X as i32..(APP_MENU_BUTTON_X + APP_MENU_BUTTON_WIDTH) as i32)
            .contains(&x)
    {
        desktop.app_menu_open = !desktop.app_menu_open;
        return true;
    }
    if desktop.app_menu_open {
        if let Some(app) = app_menu_app_at(x, y) {
            desktop.open(app, width, height);
            return true;
        }
        desktop.app_menu_open = false;
    }
    let dock_height = match desktop.layout_preset {
        LayoutPreset::ModernDock => DOCK_HEIGHT,
        LayoutPreset::ClassicPanel => 44,
    };
    let dock_y = height as i32 - dock_height as i32;
    if y >= dock_y
        && let Some(app) = dock_app_at(x, width, desktop.layout_preset)
    {
        desktop.open(app, width, height);
        return true;
    }

    if desktop.app.is_none() {
        if let Some(app) = desktop_app_at(x, y) {
            desktop.open(app, width, height);
            return true;
        }
        return false;
    }

    let window_x = desktop.window_x;
    let window_y = desktop.window_y;
    let window_right = window_x + desktop.window_width as i32;
    let window_bottom = window_y + desktop.window_height as i32;
    if x < window_x || x >= window_right || y < window_y || y >= window_bottom {
        for app in desktop.window_order[..desktop.window_count]
            .iter()
            .rev()
            .flatten()
            .copied()
        {
            if Some(app) == desktop.app {
                continue;
            }
            if let Some(bounds) = desktop.saved_windows[app.index()] {
                let right = bounds.x + bounds.width as i32;
                let bottom = bounds.y + bounds.height as i32;
                if (bounds.x..right).contains(&x) && (bounds.y..bottom).contains(&y) {
                    desktop.open(app, width, height);
                    return true;
                }
            }
        }
        return false;
    }
    if y < window_y + 40 {
        if x >= window_right - 38 {
            desktop.close_active(false);
            return true;
        }
        if x >= window_right - 72 {
            desktop.toggle_maximize(width, height);
            desktop.drag_offset = None;
            return true;
        }
        if x >= window_right - 106 {
            desktop.close_active(true);
            return true;
        }
        desktop.drag_offset = Some((x - window_x, y - window_y));
        return true;
    }
    match desktop.app {
        Some(App::Files) => handle_files_click(desktop, mouse),
        Some(App::Tasks) => handle_tasks_click(desktop, mouse),
        Some(App::Disks) => handle_disks_click(desktop, mouse),
        Some(App::Settings) => handle_tuner_click(desktop, mouse, width, height),
        _ => false,
    }
}

fn handle_files_click(desktop: &mut Desktop, mouse: mouse::MouseState) -> bool {
    let x = mouse.x;
    let y = mouse.y;
    let left = desktop.window_x;
    let top = desktop.window_y;
    if (left + 12..left + 154).contains(&x) && (top + 74..top + 74 + 7 * 30).contains(&y) {
        desktop.files.location = ((y - (top + 74)) / 30) as usize;
        let mut entries = [FileEntry::EMPTY; MAX_FILES];
        let count = collect_files(&mut entries);
        let selected = entries[..count]
            .iter()
            .find(|entry| file_matches_location(entry.name(), desktop.files.location))
            .map(|entry| entry.name());
        if let Some(name) = selected {
            desktop.files.select(name);
        } else {
            desktop.files.selected_len = 0;
            desktop.files.preview_len = 0;
        }
        return true;
    }
    if (left + 168..left + 216).contains(&x) && (top + 48..top + 82).contains(&y) {
        desktop.files.create_file();
        return true;
    }
    if (left + 220..left + 268).contains(&x) && (top + 48..top + 82).contains(&y) {
        desktop.files.delete_file();
        return true;
    }
    if (left + 272..left + 320).contains(&x) && (top + 48..top + 82).contains(&y) {
        desktop.files.copy_file();
        return true;
    }
    if (left + 324..left + 380).contains(&x) && (top + 48..top + 82).contains(&y) {
        desktop.files.begin_rename();
        return true;
    }
    if (left + 384..left + 436).contains(&x) && (top + 48..top + 82).contains(&y) {
        desktop.files.message = "MOVE NEEDS DIRECTORY SUPPORT IN MYOSFS";
        return true;
    }
    let list_top = top + 108;
    if y < list_top || x >= left + (desktop.window_width * 3 / 5) as i32 {
        return false;
    }
    let row = ((y - list_top) / 28) as usize;
    let mut entries = [FileEntry::EMPTY; MAX_FILES];
    let count = collect_files(&mut entries);
    if let Some(entry) = entries[..count]
        .iter()
        .filter(|entry| file_matches_location(entry.name(), desktop.files.location))
        .nth(row)
    {
        desktop.files.select(entry.name());
        return true;
    }
    false
}

fn handle_tuner_click(
    desktop: &mut Desktop,
    mouse: mouse::MouseState,
    width: usize,
    height: usize,
) -> bool {
    let left = desktop.window_x;
    let top = desktop.window_y;
    let midpoint = left + desktop.window_width as i32 / 2;
    if (top + 112..top + 148).contains(&mouse.y) {
        if (left + 26..midpoint - 4).contains(&mouse.x) {
            set_layout_preset(desktop, LayoutPreset::ModernDock, width, height);
            return true;
        }
        if (midpoint + 4..left + desktop.window_width as i32 - 26).contains(&mouse.x) {
            set_layout_preset(desktop, LayoutPreset::ClassicPanel, width, height);
            return true;
        }
    }
    false
}

fn set_layout_preset(desktop: &mut Desktop, preset: LayoutPreset, width: usize, height: usize) {
    desktop.layout_preset = preset;
    if desktop.maximized {
        desktop.window_width = width.saturating_sub(24);
        desktop.window_height = height.saturating_sub(TOPBAR_HEIGHT + desktop.dock_height() + 16);
    } else {
        let max_y = height
            .saturating_sub(desktop.dock_height() + desktop.window_height)
            .max(TOPBAR_HEIGHT);
        desktop.window_y = desktop.window_y.min(max_y as i32);
        desktop.normal_y = desktop.window_y;
    }
    desktop.save_active_bounds();
}

fn handle_tasks_click(desktop: &mut Desktop, mouse: mouse::MouseState) -> bool {
    let left = desktop.window_x;
    let top = desktop.window_y;
    if desktop.pending_end_task.is_some() {
        let dialog_width = desktop.window_width.min(360) as i32;
        let dialog_x = left + (desktop.window_width as i32 - dialog_width) / 2;
        let dialog_y = top + desktop.window_height as i32 / 2 - 48;
        if (dialog_x..dialog_x + dialog_width).contains(&mouse.x)
            && (dialog_y..dialog_y + 96).contains(&mouse.y)
        {
            if (dialog_y + 52..dialog_y + 86).contains(&mouse.y) {
                let confirm_x = dialog_x + dialog_width / 2 - 100;
                let cancel_x = dialog_x + dialog_width / 2 + 8;
                if (confirm_x..confirm_x + 92).contains(&mouse.x) {
                    confirm_end_task(desktop, true);
                } else if (cancel_x..cancel_x + 80).contains(&mouse.x) {
                    confirm_end_task(desktop, false);
                }
            }
            return true;
        }
        return false;
    }
    if (left + 10..left + 142).contains(&mouse.x)
        && (top + 74..top + 74 + 4 * 38).contains(&mouse.y)
    {
        let tab = ((mouse.y - top - 74) / 38) as usize;
        if tab < 4 {
            desktop.task_tab = tab;
            return true;
        }
    }
    if desktop.task_tab == 1 {
        let visible_rows =
            (desktop.window_height.saturating_sub(146) / 28).min(crate::scheduler::MAX_PROCESSES);
        if mouse.y >= top + 146
            && mouse.x >= left + desktop.window_width as i32 - 92
            && mouse.x < left + desktop.window_width as i32 - 12
        {
            let row = ((mouse.y - (top + 146)) / 28) as usize;
            if row >= visible_rows {
                return false;
            }
            let mut processes =
                [crate::scheduler::ProcessInfo::EMPTY; crate::scheduler::MAX_PROCESSES];
            let count = crate::scheduler::process_snapshot(&mut processes);
            if let Some(process) = processes[..count].get(row) {
                if process.status != crate::scheduler::ProcessStatus::Exited {
                    desktop.pending_end_task = Some(process.pid);
                }
                return true;
            }
        }
    }
    false
}

fn confirm_end_task(desktop: &mut Desktop, confirm: bool) {
    let Some(pid) = desktop.pending_end_task.take() else {
        return;
    };
    if !confirm {
        desktop.task_message = "TERMINATION CANCELLED";
        return;
    }
    desktop.task_message = match crate::scheduler::terminate(pid) {
        Ok(()) => "PROCESS TERMINATED",
        Err(error) => error,
    };
}

fn handle_disks_click(desktop: &mut Desktop, mouse: mouse::MouseState) -> bool {
    if desktop.pending_format || desktop.pending_partition_action.is_some() {
        return false;
    }
    let left = desktop.window_x;
    let top = desktop.window_y;
    let right = left + desktop.window_width as i32;
    if (right - 332..right - 234).contains(&mouse.x)
        && (top + 48..top + 84).contains(&mouse.y)
    {
        desktop.pending_partition_action = Some(PartitionAction::Create);
        return true;
    }
    if (right - 232..right - 134).contains(&mouse.x)
        && (top + 48..top + 84).contains(&mouse.y)
    {
        if let Some(index) = desktop.selected_partition {
            desktop.pending_partition_action = Some(PartitionAction::Delete(index));
        } else {
            desktop.files.message = "SELECT A PARTITION FIRST";
        }
        return true;
    }
    if (right - 120..right - 22).contains(&mouse.x) && (top + 48..top + 84).contains(&mouse.y) {
        desktop.pending_format = true;
        return true;
    }
    let row_top = top + 244;
    let row_height = 24;
    if mouse.x >= left + 22 && mouse.x < right - 22 {
        for index in 0..128 {
            let row_y = row_top + index as i32 * row_height;
            if (row_y..row_y + row_height).contains(&mouse.y) {
                let mut selected = None;
                let mut row = 0usize;
                let Some(device) = crate::block::device() else {
                    return false;
                };
                let _ = gpt::enumerate(device, |partition| {
                    if row == index {
                        selected = Some(partition.index);
                    }
                    row += 1;
                });
                if let Some(index) = selected {
                    desktop.selected_partition = Some(index);
                    desktop.files.message = "PARTITION SELECTED";
                    return true;
                }
            }
        }
    }
    false
}

fn confirm_format(desktop: &mut Desktop, confirm: bool) {
    desktop.pending_format = false;
    if !confirm {
        desktop.files.message = "FORMAT CANCELLED";
        return;
    }
    let Some(device) = crate::block::device() else {
        desktop.files.message = "NO STORAGE DEVICE";
        return;
    };
    match gpt::find_myosfs(device) {
        Ok(Some(partition)) => match crate::myosfs::format_disk(partition) {
            Ok(()) => desktop.files.message = "MYOSFS FORMATTED",
            Err(error) => desktop.files.message = error,
        },
        Ok(None) => desktop.files.message = "MYOSFS PARTITION NOT FOUND",
        Err(error) => desktop.files.message = error,
    }
}

fn confirm_partition_action(desktop: &mut Desktop, confirm: bool) {
    let Some(action) = desktop.pending_partition_action.take() else {
        return;
    };
    if !confirm {
        desktop.files.message = "PARTITION ACTION CANCELLED";
        return;
    }
    let Some(device) = crate::block::device() else {
        desktop.files.message = "NO STORAGE DEVICE";
        return;
    };
    match action {
        PartitionAction::Create => match gpt::largest_free_range(device) {
            Ok(Some((first_lba, last_lba))) => {
                match gpt::create_partition(device, gpt::MYOSFS_TYPE_GUID, first_lba, last_lba) {
                    Ok(index) => {
                        let mut format_error = None;
                        match gpt::enumerate(device, |partition| {
                            if partition.index == index {
                                if let Err(error) = crate::myosfs::format_disk(*partition) {
                                    format_error = Some(error);
                                }
                            }
                        }) {
                            Ok(_) => match format_error {
                                Some(error) => desktop.files.message = error,
                                None => {
                                    desktop.selected_partition = Some(index);
                                    desktop.files.message = "MYOSFS PARTITION CREATED";
                                }
                            },
                            Err(error) => desktop.files.message = error,
                        }
                    }
                    Err(error) => desktop.files.message = error,
                }
            }
            Ok(None) => desktop.files.message = "NO FREE GPT RANGE",
            Err(error) => desktop.files.message = error,
        },
        PartitionAction::Delete(index) => {
            let mut is_myosfs = false;
            let enumerate_result = gpt::enumerate(device, |partition| {
                if partition.index == index && partition.type_guid == gpt::MYOSFS_TYPE_GUID {
                    is_myosfs = true;
                }
            });
            if enumerate_result.is_err() {
                desktop.files.message = "GPT READ FAILED";
                return;
            }
            if is_myosfs {
                crate::myosfs::unmount_disk();
            }
            match gpt::delete_partition(device, index) {
                Ok(()) => {
                    desktop.selected_partition = None;
                    desktop.files.message = "PARTITION DELETED";
                    if is_myosfs {
                        desktop.files.message = "MYOSFS PARTITION DELETED";
                    }
                }
                Err(error) => desktop.files.message = error,
            }
        }
    }
}

fn move_window(
    desktop: &mut Desktop,
    mouse: mouse::MouseState,
    width: usize,
    height: usize,
) -> bool {
    if desktop.maximized {
        return false;
    }
    let Some((offset_x, offset_y)) = desktop.drag_offset else {
        return false;
    };
    let max_x = (width - desktop.window_width) as i32;
    let max_y = (height - desktop.dock_height() - desktop.window_height).max(TOPBAR_HEIGHT) as i32;
    let next_x = (mouse.x - offset_x).clamp(0, max_x);
    let next_y = (mouse.y - offset_y).clamp(TOPBAR_HEIGHT as i32, max_y);
    let moved = next_x != desktop.window_x || next_y != desktop.window_y;
    desktop.window_x = next_x;
    desktop.window_y = next_y;
    desktop.normal_x = next_x;
    desktop.normal_y = next_y;
    desktop.save_active_bounds();
    moved
}

fn redraw(desktop: &Desktop, mouse: mouse::MouseState) {
    let mut entries = [FileEntry::EMPTY; MAX_FILES];
    let file_count = if desktop.app == Some(App::Files) {
        collect_files(&mut entries)
    } else {
        0
    };
    framebuffer::with(|screen| {
        draw_background(screen, desktop);
        draw_desktop_icons(screen, desktop.app);
        draw_dock(screen, desktop, mouse);
        for app in desktop.window_order[..desktop.window_count]
            .iter()
            .flatten()
            .copied()
        {
            if let Some(bounds) = desktop.saved_windows[app.index()] {
                draw_window(screen, desktop, app, bounds, &entries, file_count, mouse);
            }
        }
        draw_app_menu(screen, desktop, mouse);
        toggle_cursor(screen, mouse.x, mouse.y);
    });
}

fn draw_background(screen: &mut Framebuffer, desktop: &Desktop) {
    let width = screen.width();
    let height = screen.height();
    screen.fill(COLOR_BG);
    let _ = screen.blit_rgb24_scaled(
        0,
        0,
        width,
        height,
        WALLPAPER_WIDTH,
        WALLPAPER_HEIGHT,
        WALLPAPER,
    );

    match desktop.layout_preset {
        LayoutPreset::ModernDock => draw_rounded_rect(
            screen,
            12,
            8,
            width.saturating_sub(24),
            32,
            10,
            (15, 23, 42),
        ),
        LayoutPreset::ClassicPanel => {
            screen.fill_rect(0, 0, width, TOPBAR_HEIGHT, (30, 41, 59));
            screen.fill_rect(0, TOPBAR_HEIGHT - 1, width, 1, (71, 85, 105));
        }
    }
    draw_rounded_rect(screen, 20, 16, 16, 16, 5, COLOR_ACCENT);
    screen.draw_text_scaled(25, 21, "M", COLOR_BG, 1);
    screen.draw_text_scaled(43, 20, "MYOS", COLOR_TEXT, 1);
    screen.fill_rect(74, 16, 1, 16, COLOR_PANEL_LIGHT);

    let (managed, free) = crate::pmm::stats();
    let free_mb = free as u64 * 4 / 1024;
    let free_percent = if managed == 0 {
        0
    } else {
        free.saturating_mul(100) / managed
    };
    let active_app = desktop.app.map(app_name).unwrap_or("DESKTOP");
    screen.fill_rect(136, 16, 1, 16, COLOR_PANEL_LIGHT);
    screen.draw_text(84, 20, active_app, COLOR_TEXT);
    draw_rounded_rect(
        screen,
        APP_MENU_BUTTON_X,
        11,
        APP_MENU_BUTTON_WIDTH,
        22,
        6,
        if desktop.app_menu_open {
            COLOR_PANEL_LIGHT
        } else {
            (51, 65, 85)
        },
    );
    screen.draw_text(APP_MENU_BUTTON_X + 9, 18, "APPS v", COLOR_TEXT);

    if width >= 640 {
        let clock_x = width / 2 - 33;
        screen.fill_rect(clock_x.saturating_sub(12), 16, 1, 16, COLOR_PANEL_LIGHT);
        draw_rtc_clock(screen, clock_x, 20);
    }

    if width >= 900 {
        draw_topbar_metrics(
            screen,
            width.saturating_sub(384),
            20,
            desktop.cpu_usage,
            free_mb,
            free_percent,
            crate::block::device().is_some(),
        );
    } else {
        draw_cpu_metric(screen, width.saturating_sub(72), 20, desktop.cpu_usage);
    }
}

fn draw_topbar_metrics(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    cpu_usage: Option<u8>,
    free_mb: u64,
    free_percent: usize,
    has_disk: bool,
) {
    let mut cursor = draw_cpu_metric(screen, x, y, cpu_usage) + 8;
    screen.draw_text(cursor, y, "PMM", COLOR_MUTED);
    cursor += 24;
    draw_u64(screen, cursor, y, free_mb, &mut [0; 20], COLOR_TEXT);
    cursor += decimal_digits(free_mb) * 6;
    screen.draw_text(cursor, y, "M", COLOR_MUTED);
    cursor += 12;
    draw_u64(
        screen,
        cursor,
        y,
        free_percent as u64,
        &mut [0; 20],
        COLOR_TEXT,
    );
    cursor += decimal_digits(free_percent as u64) * 6;
    screen.draw_text(cursor, y, "%FREE", COLOR_MUTED);
    cursor += 36;
    screen.draw_text(
        cursor,
        y,
        if has_disk { "DISK AHCI" } else { "DISK N/A" },
        COLOR_MUTED,
    );
    cursor += 60;
    screen.draw_text(cursor, y, "NET OFF", COLOR_MUTED);
    cursor += 48;
    screen.draw_text(cursor, y, "BT N/A", COLOR_MUTED);
    cursor += 42;
    screen.draw_text(cursor, y, "AI IDLE", COLOR_MUTED);
}

fn draw_cpu_metric(screen: &mut Framebuffer, x: usize, y: usize, usage: Option<u8>) -> usize {
    screen.draw_text(x, y, "CPU", COLOR_MUTED);
    let value_x = x + 24;
    if let Some(usage) = usage {
        draw_u64(screen, value_x, y, usage as u64, &mut [0; 20], COLOR_TEXT);
        screen.draw_text(
            value_x + decimal_digits(usage as u64) * 6,
            y,
            "%",
            COLOR_MUTED,
        );
        value_x + decimal_digits(usage as u64) * 6 + 12
    } else {
        screen.draw_text(value_x, y, "N/A", COLOR_MUTED);
        value_x + 30
    }
}

fn draw_rtc_clock(screen: &mut Framebuffer, x: usize, y: usize) {
    let Some(time) = crate::rtc::read_time() else {
        screen.draw_text(x, y, "RTC N/A", COLOR_MUTED);
        return;
    };
    let hour = time.hours;
    let bytes = [
        b'0' + hour / 10,
        b'0' + hour % 10,
        b':',
        b'0' + time.minutes / 10,
        b'0' + time.minutes % 10,
        b':',
        b'0' + time.seconds / 10,
        b'0' + time.seconds % 10,
    ];
    let clock = core::str::from_utf8(&bytes).unwrap_or("RTC N/A");
    screen.draw_text(x, y, clock, COLOR_TEXT);
}

fn draw_app_menu(screen: &mut Framebuffer, desktop: &Desktop, mouse: mouse::MouseState) {
    if !desktop.app_menu_open {
        return;
    }
    let x = APP_MENU_BUTTON_X;
    let y = 44;
    let width = 178;
    let height = 6 * 26 + 8;
    draw_rounded_rect(screen, x + 2, y + 3, width, height, 10, (8, 14, 27));
    draw_rounded_rect(screen, x, y, width, height, 10, (30, 41, 59));
    for (index, app) in DESKTOP_APPS.iter().copied().enumerate() {
        let row_y = y + 4 + index * 26;
        let hovered = (x as i32..(x + width) as i32).contains(&mouse.x)
            && (row_y as i32..(row_y + 24) as i32).contains(&mouse.y);
        if hovered || desktop.app == Some(app) {
            draw_rounded_rect(
                screen,
                x + 5,
                row_y,
                width - 10,
                23,
                5,
                if hovered {
                    COLOR_PANEL_LIGHT
                } else {
                    (41, 58, 78)
                },
            );
        }
        screen
            .blit_rgba32_scaled(
                x + 11,
                row_y + 3,
                18,
                18,
                ICON_WIDTH,
                ICON_HEIGHT,
                app_icon(app),
            )
            .expect("embedded application icon has a fixed RGBA size");
        screen.draw_text(x + 39, row_y + 8, app_name(app), COLOR_TEXT);
    }
}

fn draw_cpu_status(screen: &mut Framebuffer, x: usize, y: usize, usage: Option<u8>) -> usize {
    screen.draw_text(x, y, "CPU", COLOR_MUTED);
    let mut cursor = x + 24;
    if let Some(usage) = usage {
        draw_u64(screen, cursor, y, usage as u64, &mut [0; 20], COLOR_TEXT);
        cursor += decimal_digits(usage as u64) * 6;
        screen.draw_text(cursor, y, "PCT", COLOR_MUTED);
        cursor += 18;
        draw_memory_bar(screen, cursor + 4, y + 3, 20, 6, usage as usize, 100);
        cursor += 24;
    } else {
        screen.draw_text(cursor, y, "N/A", COLOR_MUTED);
        cursor += 18;
    }
    cursor - x
}

fn draw_desktop_icons(screen: &mut Framebuffer, active: Option<App>) {
    let apps = [
        (App::Terminal, "PROMPT"),
        (App::Files, "VAULT"),
        (App::Tasks, "PULSE"),
        (App::Disks, "SECTORS"),
        (App::Settings, "TUNER"),
        (App::Ai, "EZAGENT"),
    ];
    for (index, (app, label)) in apps.iter().enumerate() {
        draw_icon(
            screen,
            28,
            82 + index * 82,
            label,
            *app,
            active == Some(*app),
        );
    }

    draw_rounded_rect(screen, 176, 124, 300, 76, 12, (15, 23, 42));
    screen.draw_text_scaled(192, 142, "MYOS DESKTOP", COLOR_TEXT, 2);
    screen.draw_text(194, 168, "LOCAL-FIRST SYSTEM", COLOR_MUTED);
}

fn draw_icon(screen: &mut Framebuffer, x: usize, y: usize, label: &str, app: App, active: bool) {
    if active {
        draw_rounded_rect(screen, x - 4, y - 4, 88, 76, 10, (30, 41, 59));
    }
    draw_rounded_rect(screen, x + 14, y, 44, 40, 10, COLOR_PANEL);
    screen
        .blit_rgba32_scaled(
            x + 16,
            y + 2,
            ICON_WIDTH,
            ICON_HEIGHT,
            ICON_WIDTH,
            ICON_HEIGHT,
            app_icon(app),
        )
        .expect("embedded application icon has a fixed RGBA size");
    screen.draw_text(x + 4, y + 48, label, COLOR_TEXT);
}

fn draw_dock(screen: &mut Framebuffer, desktop: &Desktop, mouse: mouse::MouseState) {
    let width = screen.width();
    let (start, button, gap) = dock_geometry(width, desktop.layout_preset);
    let (y, panel_height, icon_width, icon_height) = match desktop.layout_preset {
        LayoutPreset::ModernDock => (screen.height() - DOCK_HEIGHT, DOCK_HEIGHT - 8, 38, 34),
        LayoutPreset::ClassicPanel => (screen.height() - 44, 44, 30, 27),
    };
    let total = DESKTOP_APPS.len() * button + (DESKTOP_APPS.len() - 1) * gap;
    if desktop.layout_preset == LayoutPreset::ModernDock {
        draw_rounded_rect(
            screen,
            start.saturating_sub(10),
            y + 3,
            total + 20,
            panel_height,
            14,
            (15, 23, 42),
        );
    } else {
        screen.fill_rect(0, y, width, panel_height, (30, 41, 59));
        screen.fill_rect(0, y, width, 1, (71, 85, 105));
    }
    for (index, app) in DESKTOP_APPS.iter().enumerate() {
        let x = start + index * (button + gap);
        let hovered = (mouse.x >= x as i32 && mouse.x < (x + button) as i32)
            && (mouse.y >= (y + 4) as i32
                && mouse.y
                    < (y + if desktop.layout_preset == LayoutPreset::ModernDock {
                        54
                    } else {
                        40
                    }) as i32);
        if hovered || desktop.app == Some(*app) {
            draw_rounded_rect(
                screen,
                x,
                y + if hovered { 5 } else { 7 },
                button,
                if desktop.layout_preset == LayoutPreset::ModernDock {
                    42
                } else {
                    32
                },
                if desktop.layout_preset == LayoutPreset::ModernDock {
                    11
                } else {
                    6
                },
                COLOR_PANEL_LIGHT,
            );
        }
        screen
            .blit_rgba32_scaled(
                x + (button - icon_width) / 2,
                y + if desktop.layout_preset == LayoutPreset::ModernDock {
                    10
                } else {
                    8
                },
                icon_width,
                icon_height,
                ICON_WIDTH,
                ICON_HEIGHT,
                app_icon(*app),
            )
            .expect("embedded application icon has a fixed RGBA size");
        if desktop.is_open(*app) {
            draw_rounded_rect(
                screen,
                x + button / 2 - 5,
                y + if desktop.layout_preset == LayoutPreset::ModernDock {
                    48
                } else {
                    36
                },
                10,
                3,
                1,
                if desktop.app == Some(*app) {
                    COLOR_ACCENT
                } else {
                    COLOR_MUTED
                },
            );
        }
    }
}

fn draw_window(
    screen: &mut Framebuffer,
    desktop: &Desktop,
    app: App,
    bounds: WindowBounds,
    files: &[FileEntry; MAX_FILES],
    file_count: usize,
    mouse: mouse::MouseState,
) {
    let x = bounds.x as usize;
    let y = bounds.y as usize;
    let width = bounds.width;
    let height = bounds.height;
    let title = match app {
        App::Terminal => "PROMPT",
        App::Files => "VAULT",
        App::Tasks => "PULSE",
        App::Disks => "SECTORS",
        App::Settings => "TUNER",
        App::Ai => "EZAGENT",
    };
    draw_rounded_rect(screen, x + 5, y + 7, width, height, 12, (5, 8, 16));
    draw_rounded_rect(
        screen,
        x.saturating_sub(1),
        y.saturating_sub(1),
        width + 2,
        height + 2,
        12,
        (71, 85, 105),
    );
    draw_rounded_rect(screen, x, y, width, height, 11, COLOR_PANEL);
    draw_rounded_rect(screen, x, y, width, 42, 11, (30, 41, 59));
    screen.fill_rect(x + 1, y + 28, width - 2, 14, (30, 41, 59));
    let (app_glyph, app_color) = app_glyph_color(app);
    draw_rounded_rect(screen, x + 14, y + 9, 24, 24, 7, app_color);
    screen.draw_text_scaled(x + 22, y + 17, app_glyph, COLOR_TEXT, 1);
    screen.draw_text_scaled(x + 46, y + 17, title, COLOR_TEXT, 1);
    let minimize_hovered = mouse.x >= (x + width - 98) as i32
        && mouse.x < (x + width - 74) as i32
        && (y + 9..y + 33).contains(&(mouse.y.max(0) as usize));
    let maximize_hovered = mouse.x >= (x + width - 66) as i32
        && mouse.x < (x + width - 42) as i32
        && (y + 9..y + 33).contains(&(mouse.y.max(0) as usize));
    let close_hovered = mouse.x >= (x + width - 34) as i32
        && mouse.x < (x + width - 10) as i32
        && (y + 9..y + 33).contains(&(mouse.y.max(0) as usize));
    draw_rounded_rect(
        screen,
        x + width - 98,
        y + 9,
        24,
        24,
        8,
        if minimize_hovered {
            COLOR_ACCENT
        } else {
            (71, 85, 105)
        },
    );
    draw_rounded_rect(
        screen,
        x + width - 66,
        y + 9,
        24,
        24,
        8,
        if maximize_hovered {
            COLOR_ACCENT
        } else {
            (71, 85, 105)
        },
    );
    draw_rounded_rect(
        screen,
        x + width - 34,
        y + 9,
        24,
        24,
        8,
        if close_hovered {
            (255, 255, 255)
        } else {
            (248, 113, 113)
        },
    );
    screen.fill_rect(x + width - 92, y + 20, 12, 2, COLOR_TEXT);
    screen.fill_rect(x + width - 60, y + 15, 12, 1, COLOR_TEXT);
    screen.fill_rect(x + width - 60, y + 25, 12, 1, COLOR_TEXT);
    screen.fill_rect(x + width - 60, y + 15, 1, 11, COLOR_TEXT);
    screen.fill_rect(x + width - 49, y + 15, 1, 11, COLOR_TEXT);
    if bounds.maximized {
        screen.fill_rect(x + width - 57, y + 18, 8, 1, COLOR_ACCENT);
    }
    screen.draw_text(
        x + width - 27,
        y + 17,
        "X",
        if close_hovered {
            (248, 113, 113)
        } else {
            COLOR_TEXT
        },
    );
    match app {
        App::Terminal => draw_terminal(screen, desktop, x, y, width, height),
        App::Files => draw_files(
            screen, desktop, x, y, width, height, files, file_count, mouse,
        ),
        App::Tasks => draw_tasks(
            screen,
            desktop.task_tab,
            desktop.cpu_usage,
            &desktop.cpu_history,
            desktop.cpu_sample_count,
            desktop.cpu_next_sample,
            desktop.pending_end_task,
            desktop.task_message,
            x,
            y,
            width,
            height,
            mouse,
        ),
        App::Disks => draw_disks(screen, desktop, x, y, width, height),
        App::Settings => draw_settings(screen, desktop, x, y, width),
        App::Ai => draw_ai(screen, x, y, width, height),
    }
}

fn draw_terminal(
    screen: &mut Framebuffer,
    desktop: &Desktop,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) {
    draw_rounded_rect(
        screen,
        x + 2,
        y + 42,
        width - 4,
        height - 44,
        8,
        (15, 23, 42),
    );
    let visible = ((height - 92) / 20).min(HISTORY_LINES);
    let start = desktop.terminal.count.saturating_sub(visible);
    for row in 0..desktop.terminal.count.saturating_sub(start) {
        let index = (desktop.terminal.first + start + row) % HISTORY_LINES;
        let text =
            core::str::from_utf8(&desktop.terminal.lines[index][..desktop.terminal.lengths[index]])
                .expect("terminal history stores UTF-8");
        screen.draw_text(x + 18, y + 58 + row * 20, text, COLOR_TEXT);
    }

    let input_y = y + height - 36;
    draw_rounded_rect(screen, x + 12, input_y - 6, width - 24, 26, 7, COLOR_PANEL);
    screen.draw_text(x + 22, input_y + 2, "MYOS>", COLOR_ACCENT);
    let input = core::str::from_utf8(&desktop.terminal.input[..desktop.terminal.input_len])
        .expect("terminal input accepts ASCII only");
    screen.draw_text(x + 62, input_y + 2, input, COLOR_TEXT);
    if crate::timer::ticks() / 50 % 2 == 0 {
        screen.fill_rect(
            x + 62 + desktop.terminal.input_len * 6,
            input_y,
            1,
            9,
            COLOR_TEXT,
        );
    }
}

fn draw_files(
    screen: &mut Framebuffer,
    desktop: &Desktop,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    entries: &[FileEntry; MAX_FILES],
    file_count: usize,
    mouse: mouse::MouseState,
) {
    draw_rounded_rect(
        screen,
        x + 2,
        y + 42,
        width - 4,
        height - 44,
        8,
        (15, 23, 42),
    );
    draw_rounded_rect(screen, x + 4, y + 46, 146, height - 52, 7, (30, 41, 59));
    screen.draw_text(x + 16, y + 58, "QUICK ACCESS", COLOR_MUTED);
    let locations = [
        "HOME",
        "DOCUMENTS",
        "DOWNLOADS",
        "MUSIC",
        "PICTURES",
        "VIDEOS",
        "SYSTEM MYOS",
    ];
    for (index, label) in locations.iter().enumerate() {
        let row_y = y + 74 + index * 30;
        if desktop.files.location == index {
            draw_rounded_rect(screen, x + 10, row_y, 134, 26, 6, COLOR_PANEL_LIGHT);
        }
        screen.draw_text(
            x + 20,
            row_y + 10,
            label,
            if desktop.files.location == index {
                COLOR_TEXT
            } else {
                COLOR_MUTED
            },
        );
    }

    let content_x = x + 160;
    screen.draw_text(
        content_x + 8,
        y + 56,
        locations[desktop.files.location.min(locations.len() - 1)],
        COLOR_TEXT,
    );
    let actions = [
        (168, 48, "NEW", (14, 116, 144)),
        (220, 48, "DELETE", (127, 29, 29)),
        (272, 48, "COPY", (30, 105, 122)),
        (324, 56, "RENAME", (71, 85, 105)),
        (384, 52, "MOVE", (71, 85, 105)),
    ];
    for (offset, button_width, label, color) in actions {
        let hovered = mouse.x >= (x + offset) as i32
            && mouse.x < (x + offset + button_width) as i32
            && (y + 48..y + 82).contains(&(mouse.y.max(0) as usize));
        draw_rounded_rect(
            screen,
            x + offset,
            y + 48,
            button_width,
            26,
            6,
            if hovered { COLOR_ACCENT } else { color },
        );
        screen.draw_text(x + offset + 6, y + 58, label, COLOR_TEXT);
    }
    let list_width = width.saturating_mul(3) / 5 - 164;
    draw_rounded_rect(
        screen,
        content_x + 2,
        y + 84,
        list_width,
        height.saturating_sub(104),
        7,
        (30, 41, 59),
    );
    screen.draw_text(content_x + 12, y + 94, "NAME", COLOR_MUTED);
    screen.draw_text(content_x + 222, y + 94, "TYPE", COLOR_MUTED);
    screen.draw_text(content_x + 282, y + 94, "SIZE", COLOR_MUTED);

    let list_top = y + 108;
    let rows = ((height.saturating_sub(132)) / 28).min(MAX_FILES);
    let visible_entries = entries[..file_count]
        .iter()
        .filter(|entry| file_matches_location(entry.name(), desktop.files.location));
    for (row, entry) in visible_entries.take(rows).enumerate() {
        let row_y = list_top + row * 28;
        if desktop.files.selected_name() == Some(entry.name()) {
            draw_rounded_rect(
                screen,
                content_x + 8,
                row_y,
                list_width.saturating_sub(16),
                24,
                5,
                (14, 116, 144),
            );
        }
        let color = if desktop.files.selected_name() == Some(entry.name()) {
            COLOR_TEXT
        } else {
            COLOR_MUTED
        };
        screen.draw_text(content_x + 16, row_y + 8, entry.name(), color);
        screen.draw_text(
            content_x + 222,
            row_y + 8,
            file_type(entry.name()),
            COLOR_MUTED,
        );
        draw_u64(
            screen,
            content_x + 282,
            row_y + 8,
            entry.size as u64,
            &mut [0; 20],
            color,
        );
        screen.draw_text(content_x + 318, row_y + 8, "B", COLOR_MUTED);
    }

    let preview_x = x + width * 3 / 5 + 4;
    let preview_y = y + 88;
    draw_rounded_rect(
        screen,
        preview_x,
        preview_y,
        width.saturating_sub(width * 3 / 5 + 18),
        height.saturating_sub(108),
        7,
        (30, 41, 59),
    );
    screen.draw_text(
        preview_x + 12,
        preview_y + 12,
        vfs::FILESYSTEM_NAME,
        COLOR_ACCENT,
    );
    if let Some(name) = desktop.files.selected_name() {
        screen.draw_text(preview_x + 12, preview_y + 38, name, COLOR_TEXT);
        screen.draw_text(preview_x + 12, preview_y + 62, file_type(name), COLOR_MUTED);
        let selected_size = entries[..file_count]
            .iter()
            .find(|entry| entry.name() == name)
            .map(|entry| entry.size)
            .unwrap_or(0);
        draw_u64(
            screen,
            preview_x + 12,
            preview_y + 82,
            selected_size as u64,
            &mut [0; 20],
            COLOR_TEXT,
        );
        screen.draw_text(preview_x + 48, preview_y + 82, "BYTES", COLOR_MUTED);
        if desktop.files.binary {
            screen.draw_text(preview_x + 12, preview_y + 108, "BINARY FILE", COLOR_MUTED);
        } else {
            let text = core::str::from_utf8(&desktop.files.preview[..desktop.files.preview_len])
                .expect("file preview stores UTF-8");
            for (line, contents) in text
                .lines()
                .take(height.saturating_sub(240) / 16)
                .enumerate()
            {
                screen.draw_text(
                    preview_x + 12,
                    preview_y + 108 + line * 16,
                    contents,
                    COLOR_MUTED,
                );
            }
            if desktop.files.preview_len == 0 {
                screen.draw_text(preview_x + 12, preview_y + 108, "EMPTY FILE", COLOR_MUTED);
            }
        }
    } else {
        screen.draw_text(
            preview_x + 12,
            preview_y + 38,
            "NO FILE SELECTED",
            COLOR_MUTED,
        );
    }
    let location_status = if desktop.files.location == 6 {
        "SYSTEM FILES ARE NOT USER-MANAGED"
    } else if desktop.files.location > 0 && desktop.files.location < 6 {
        "VIRTUAL FILTER; MYOSFS DOES NOT STORE FOLDERS"
    } else {
        "QUICK ACCESS"
    };
    screen.draw_text(content_x + 8, y + height - 30, location_status, COLOR_MUTED);
    if desktop.files.rename_mode {
        screen.draw_text(content_x + 8, y + height - 50, "NEW NAME:", COLOR_ACCENT);
        screen.draw_text(
            content_x + 72,
            y + height - 50,
            core::str::from_utf8(&desktop.files.rename_input[..desktop.files.rename_input_len])
                .expect("rename input accepts ASCII"),
            COLOR_TEXT,
        );
    } else {
        screen.draw_text(
            content_x + 8,
            y + height - 50,
            desktop.files.message,
            COLOR_ACCENT,
        );
    }
    if desktop.files.pending_delete_len != 0 {
        let dialog_width = width.min(340);
        let dialog_x = x + (width - dialog_width) / 2;
        let dialog_y = y + height / 2 - 48;
        draw_rounded_rect(
            screen,
            dialog_x,
            dialog_y,
            dialog_width,
            96,
            10,
            (71, 29, 39),
        );
        screen.draw_text(
            dialog_x + 16,
            dialog_y + 20,
            if desktop.files.rename_target_len != 0 {
                "CONFIRM RENAME?"
            } else {
                "DELETE SELECTED FILE?"
            },
            COLOR_TEXT,
        );
        screen.draw_text(
            dialog_x + 16,
            dialog_y + 48,
            "Y CONFIRM    N CANCEL",
            COLOR_TEXT,
        );
    }
}

fn draw_tasks(
    screen: &mut Framebuffer,
    tab: usize,
    cpu_usage: Option<u8>,
    cpu_history: &[u8; CPU_HISTORY_LEN],
    cpu_sample_count: usize,
    cpu_next_sample: usize,
    pending_end_task: Option<u32>,
    task_message: &str,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    mouse: mouse::MouseState,
) {
    let sidebar_width = 136.min(width / 3);
    draw_rounded_rect(
        screen,
        x + 2,
        y + 42,
        width.saturating_sub(4),
        height.saturating_sub(44),
        8,
        (15, 23, 42),
    );
    draw_rounded_rect(
        screen,
        x + 4,
        y + 46,
        sidebar_width.saturating_sub(6),
        height.saturating_sub(52),
        7,
        (30, 41, 59),
    );
    screen.draw_text(x + 16, y + 58, "SYSTEM", COLOR_MUTED);
    let nav = ["OVERVIEW", "PROCESSES", "STORAGE", "AI ANALYTICS"];
    for (index, label) in nav.iter().enumerate() {
        let row_y = y + 74 + index * 38;
        let hovered = mouse.x >= (x + 10) as i32
            && mouse.x < (x + sidebar_width.saturating_sub(8)) as i32
            && mouse.y >= (row_y as i32)
            && mouse.y < (row_y + 30) as i32;
        if tab == index || hovered {
            draw_rounded_rect(
                screen,
                x + 10,
                row_y,
                sidebar_width.saturating_sub(18),
                30,
                6,
                COLOR_PANEL_LIGHT,
            );
        }
        screen.draw_text(
            x + 18,
            row_y + 11,
            label,
            if tab == index || hovered {
                COLOR_TEXT
            } else {
                COLOR_MUTED
            },
        );
    }

    let content_x = x + sidebar_width + 8;
    let content_width = width.saturating_sub(sidebar_width + 18);
    screen.draw_text(content_x + 8, y + 56, nav[tab.min(3)], COLOR_ACCENT);
    match tab {
        0 => draw_task_overview(
            screen,
            content_x,
            y,
            content_width,
            cpu_usage,
            cpu_history,
            cpu_sample_count,
            cpu_next_sample,
        ),
        1 => {
            let visible_rows =
                (height.saturating_sub(146) / 28).min(crate::scheduler::MAX_PROCESSES);
            let card_height = 82 + visible_rows * 28;
            draw_card(screen, content_x, y + 78, content_width, card_height);
            screen.draw_text(content_x + 16, y + 96, "PROCESS LIST", COLOR_TEXT);
            screen.draw_text(
                content_x + 16,
                y + 124,
                "PID  NAME  STATUS  MEM KB",
                COLOR_MUTED,
            );
            let mut processes =
                [crate::scheduler::ProcessInfo::EMPTY; crate::scheduler::MAX_PROCESSES];
            let count = crate::scheduler::process_snapshot(&mut processes);
            let rows = count.min(visible_rows);
            if rows == 0 {
                screen.draw_text(content_x + 16, y + 158, "NO USER PROCESSES", COLOR_MUTED);
            }
            let end_x = content_x + content_width.saturating_sub(88);
            for (index, process) in processes[..rows].iter().enumerate() {
                let row_y = y + 146 + index * 28;
                let hovered = mouse.x >= end_x as i32
                    && mouse.x < (end_x + 76) as i32
                    && mouse.y >= row_y as i32
                    && mouse.y < (row_y + 24) as i32;
                screen.draw_text(content_x + 16, row_y + 7, "PID", COLOR_MUTED);
                draw_u64(
                    screen,
                    content_x + 40,
                    row_y + 7,
                    process.pid as u64,
                    &mut [0; 20],
                    COLOR_TEXT,
                );
                let name = process.name();
                let name_length = name.len().min(18);
                screen.draw_text(content_x + 72, row_y + 7, &name[..name_length], COLOR_TEXT);
                screen.draw_text(
                    content_x + 190,
                    row_y + 7,
                    process.status.label(),
                    COLOR_MUTED,
                );
                draw_u64(
                    screen,
                    content_x + 270,
                    row_y + 7,
                    process.memory_bytes as u64 / 1024,
                    &mut [0; 20],
                    COLOR_TEXT,
                );
                if process.status == crate::scheduler::ProcessStatus::Exited {
                    screen.draw_text(end_x + 10, row_y + 7, "EXITED", COLOR_MUTED);
                } else {
                    draw_rounded_rect(
                        screen,
                        end_x,
                        row_y + 1,
                        76,
                        22,
                        6,
                        if hovered {
                            (248, 113, 113)
                        } else {
                            (127, 45, 58)
                        },
                    );
                    screen.draw_text(end_x + 12, row_y + 8, "END TASK", COLOR_TEXT);
                }
            }
            screen.draw_text(
                content_x + 16,
                y + 78 + card_height,
                task_message,
                COLOR_ACCENT,
            );

            if let Some(pid) = pending_end_task {
                let dialog_width = width.min(360);
                let dialog_x = x + (width - dialog_width) / 2;
                let dialog_y = y + height / 2 - 48;
                draw_rounded_rect(
                    screen,
                    dialog_x,
                    dialog_y,
                    dialog_width,
                    96,
                    10,
                    (71, 29, 39),
                );
                screen.draw_text(
                    dialog_x + 16,
                    dialog_y + 16,
                    "END THIS PROCESS?",
                    COLOR_TEXT,
                );
                screen.draw_text(dialog_x + 16, dialog_y + 34, "PID", COLOR_MUTED);
                draw_u64(
                    screen,
                    dialog_x + 40,
                    dialog_y + 34,
                    pid as u64,
                    &mut [0; 20],
                    COLOR_TEXT,
                );
                draw_rounded_rect(
                    screen,
                    dialog_x + dialog_width / 2 - 100,
                    dialog_y + 58,
                    92,
                    28,
                    7,
                    (185, 55, 71),
                );
                draw_rounded_rect(
                    screen,
                    dialog_x + dialog_width / 2 + 8,
                    dialog_y + 58,
                    80,
                    28,
                    7,
                    COLOR_PANEL_LIGHT,
                );
                screen.draw_text(
                    dialog_x + dialog_width / 2 - 81,
                    dialog_y + 68,
                    "CONFIRM",
                    COLOR_TEXT,
                );
                screen.draw_text(
                    dialog_x + dialog_width / 2 + 24,
                    dialog_y + 68,
                    "CANCEL",
                    COLOR_TEXT,
                );
            }
        }
        2 => {
            draw_card(screen, content_x, y + 78, content_width, 148);
            screen.draw_text(content_x + 16, y + 96, "STORAGE SUMMARY", COLOR_TEXT);
            if let Some(device) = crate::block::device() {
                let disk_mib = device.sector_count().saturating_mul(512) / (1024 * 1024);
                screen.draw_text(content_x + 16, y + 126, "AHCI DISK CAPACITY", COLOR_MUTED);
                draw_u64(
                    screen,
                    content_x + 154,
                    y + 126,
                    disk_mib,
                    &mut [0; 20],
                    COLOR_TEXT,
                );
                screen.draw_text(content_x + 190, y + 126, "MIB", COLOR_MUTED);
                let (files, bytes) = crate::myosfs::usage();
                screen.draw_text(
                    content_x + 16,
                    y + 152,
                    "MYOSFS FILES / DATA BYTES",
                    COLOR_MUTED,
                );
                draw_u64(
                    screen,
                    content_x + 190,
                    y + 152,
                    files as u64,
                    &mut [0; 20],
                    COLOR_TEXT,
                );
                screen.draw_text(content_x + 214, y + 152, "/", COLOR_MUTED);
                draw_u64(
                    screen,
                    content_x + 228,
                    y + 152,
                    bytes as u64,
                    &mut [0; 20],
                    COLOR_TEXT,
                );
                screen.draw_text(
                    content_x + 16,
                    y + 186,
                    "PARTITION CAPACITY IS SHOWN IN DISK MANAGER",
                    COLOR_MUTED,
                );
            } else {
                screen.draw_text(
                    content_x + 16,
                    y + 132,
                    "AHCI STORAGE NOT AVAILABLE",
                    COLOR_MUTED,
                );
            }
        }
        _ => {
            draw_card(screen, content_x, y + 78, content_width, 148);
            screen.draw_text(content_x + 16, y + 96, "LOCAL AI ANALYTICS", COLOR_TEXT);
            screen.draw_text(
                content_x + 16,
                y + 128,
                "NO LOCAL MODEL IS RUNNING",
                COLOR_ACCENT,
            );
            screen.draw_text(
                content_x + 16,
                y + 154,
                "WAITING FOR USERSpace RUNTIME (PHASE 9)",
                COLOR_MUTED,
            );
            screen.draw_text(
                content_x + 16,
                y + 186,
                "METRICS ARE NOT SENT TO AN AI SERVICE",
                COLOR_MUTED,
            );
        }
    }
}

fn draw_task_overview(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    width: usize,
    cpu_usage: Option<u8>,
    cpu_history: &[u8; CPU_HISTORY_LEN],
    cpu_sample_count: usize,
    cpu_next_sample: usize,
) {
    let (managed, free) = crate::pmm::stats();
    let (heap_total, heap_free) = crate::heap::stats();
    let total_mb = managed as u64 * 4 / 1024;
    let free_mb = free as u64 * 4 / 1024;
    let used_mb = managed.saturating_sub(free) as u64 * 4 / 1024;

    draw_card(screen, x, y + 78, width, 104);
    screen.draw_text(x + 16, y + 94, "PMM FRAME RANGE", COLOR_TEXT);
    screen.draw_text(x + 16, y + 116, "USED", COLOR_ACCENT);
    let mut cx = x + 112;
    draw_u64(screen, cx, y + 116, used_mb, &mut [0; 20], COLOR_TEXT);
    cx += decimal_digits(used_mb) * 6;
    screen.draw_text(cx, y + 116, "MB USED |", COLOR_MUTED);
    cx += 54;
    draw_u64(screen, cx, y + 116, free_mb, &mut [0; 20], COLOR_TEXT);
    cx += decimal_digits(free_mb) * 6;
    screen.draw_text(cx, y + 116, "MB FREE OF", COLOR_MUTED);
    cx += 66;
    draw_u64(screen, cx, y + 116, total_mb, &mut [0; 20], COLOR_TEXT);
    cx += decimal_digits(total_mb) * 6;
    screen.draw_text(cx, y + 116, "MB RANGE", COLOR_MUTED);
    draw_gradient_bar(
        screen,
        x + 16,
        y + 140,
        width.saturating_sub(32),
        9,
        managed.saturating_sub(free),
        managed,
    );
    screen.draw_text(x + 16, y + 158, "HEAP", COLOR_MUTED);
    let heap_used_kb = heap_total.saturating_sub(heap_free) as u64 / 1024;
    let heap_total_kb = heap_total as u64 / 1024;
    let heap_free_kb = heap_free as u64 / 1024;
    let mut heap_x = x + 46;
    draw_u64(
        screen,
        heap_x,
        y + 158,
        heap_used_kb,
        &mut [0; 20],
        COLOR_TEXT,
    );
    heap_x += decimal_digits(heap_used_kb) * 6;
    screen.draw_text(heap_x, y + 158, "KB /", COLOR_MUTED);
    heap_x += 24;
    draw_u64(
        screen,
        heap_x,
        y + 158,
        heap_total_kb,
        &mut [0; 20],
        COLOR_TEXT,
    );
    heap_x += decimal_digits(heap_total_kb) * 6;
    screen.draw_text(heap_x, y + 158, "KB TOTAL", COLOR_MUTED);
    heap_x += 54;
    draw_u64(
        screen,
        heap_x,
        y + 158,
        heap_free_kb,
        &mut [0; 20],
        COLOR_TEXT,
    );
    heap_x += decimal_digits(heap_free_kb) * 6;
    heap_x += 6;
    screen.draw_text(heap_x, y + 158, "KB FREE", COLOR_MUTED);
    screen.draw_text(x + 402, y + 158, "PMM FREE FRAMES", COLOR_MUTED);
    draw_u64(
        screen,
        x + 510,
        y + 158,
        free as u64,
        &mut [0; 20],
        COLOR_TEXT,
    );

    draw_card(screen, x, y + 194, width, 88);
    screen.draw_text(x + 16, y + 210, "CPU USAGE", COLOR_TEXT);
    draw_cpu_status(screen, x + width.saturating_sub(110), y + 210, cpu_usage);
    draw_rounded_rect(
        screen,
        x + 16,
        y + 230,
        width.saturating_sub(32),
        28,
        4,
        (15, 23, 42),
    );
    for grid in 1..4 {
        let grid_y = y + 230 + grid * 7;
        screen.fill_rect(
            x + 20,
            grid_y,
            width.saturating_sub(40),
            1,
            COLOR_PANEL_LIGHT,
        );
    }
    if cpu_usage.is_some() {
        draw_cpu_sparkline(
            screen,
            x + 20,
            y + 232,
            width.saturating_sub(40),
            24,
            cpu_history,
            cpu_sample_count,
            cpu_next_sample,
        );
    }
    screen.draw_text(
        x + 16,
        y + 266,
        "APPROXIMATE LOAD FROM HLT/TIMER TICK SAMPLES",
        COLOR_MUTED,
    );

    draw_card(screen, x, y + 292, width, 92);
    screen.draw_text(x + 16, y + 308, "PROCESS LIST", COLOR_TEXT);
    screen.draw_text(x + 16, y + 334, "PID  NAME  STATUS  MEM KB", COLOR_MUTED);
    let mut processes = [crate::scheduler::ProcessInfo::EMPTY; crate::scheduler::MAX_PROCESSES];
    let count = crate::scheduler::process_snapshot(&mut processes);
    if count == 0 {
        screen.draw_text(x + 16, y + 358, "NO USER PROCESSES", COLOR_MUTED);
    }
    for (index, process) in processes[..count.min(2)].iter().enumerate() {
        let row_y = y + 352 + index * 16;
        draw_u64(
            screen,
            x + 16,
            row_y,
            process.pid as u64,
            &mut [0; 20],
            COLOR_TEXT,
        );
        let name = process.name();
        screen.draw_text(x + 52, row_y, &name[..name.len().min(16)], COLOR_TEXT);
        screen.draw_text(x + 154, row_y, process.status.label(), COLOR_MUTED);
        draw_u64(
            screen,
            x + 238,
            row_y,
            process.memory_bytes as u64 / 1024,
            &mut [0; 20],
            COLOR_TEXT,
        );
    }

    draw_card(screen, x, y + 394, width, 58);
    draw_rounded_rect(screen, x + 12, y + 406, 34, 34, 10, (14, 116, 144));
    screen.draw_text_scaled(x + 21, y + 417, "AI", COLOR_TEXT, 1);
    screen.draw_text(x + 56, y + 407, "LOCAL AI ADVISOR", COLOR_ACCENT);
    screen.draw_text(
        x + 56,
        y + 428,
        "NOT RUNNING; WAITING FOR LOCAL MODEL WEIGHTS",
        COLOR_MUTED,
    );
}

fn draw_ai(screen: &mut Framebuffer, x: usize, y: usize, width: usize, height: usize) {
    draw_card(
        screen,
        x + 12,
        y + 58,
        width.saturating_sub(24),
        height.saturating_sub(76),
    );
    draw_rounded_rect(screen, x + 30, y + 82, 56, 56, 18, (14, 116, 144));
    screen.draw_text_scaled(x + 46, y + 101, "AI", COLOR_TEXT, 2);
    screen.draw_text_scaled(x + 104, y + 91, "MYOS AI ASSISTANT", COLOR_TEXT, 2);
    screen.draw_text(
        x + 104,
        y + 120,
        "LOCAL-FIRST, USERSPACE-ONLY",
        COLOR_ACCENT,
    );
    screen.draw_text(x + 30, y + 174, "STATUS: NOT RUNNING", COLOR_MUTED);
    screen.draw_text(
        x + 30,
        y + 202,
        "A LOCAL MODEL AND ISOLATED RUNTIME ARE NOT AVAILABLE YET.",
        COLOR_MUTED,
    );
    screen.draw_text(
        x + 30,
        y + 230,
        "KERNEL RESOURCE DECISIONS REMAIN UNDER KERNEL CONTROL.",
        COLOR_MUTED,
    );
    screen.draw_text(
        x + 30,
        y + 272,
        "NO DATA IS SENT TO A NETWORK SERVICE.",
        COLOR_MUTED,
    );
}

fn draw_card(screen: &mut Framebuffer, x: usize, y: usize, width: usize, height: usize) {
    draw_rounded_rect(screen, x, y, width, height, 9, (30, 41, 59));
    draw_rounded_rect(screen, x, y, width, 1, 0, (56, 70, 90));
}

fn draw_disks(
    screen: &mut Framebuffer,
    desktop: &Desktop,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) {
    let content_width = width.saturating_sub(24);
    draw_rounded_rect(
        screen,
        x + 2,
        y + 42,
        width.saturating_sub(4),
        height.saturating_sub(44),
        8,
        (15, 23, 42),
    );
    screen.draw_text(x + 22, y + 60, "STORAGE", COLOR_ACCENT);
    let Some(device) = crate::block::device() else {
        draw_card(screen, x + 16, y + 76, width.saturating_sub(32), 132);
        screen.draw_text(x + 22, y + 88, "AHCI DISK: NOT AVAILABLE", COLOR_MUTED);
        screen.draw_text(x + 22, y + 112, "WAITING FOR STORAGE DEVICE", COLOR_MUTED);
        screen.draw_text(
            x + 22,
            y + 142,
            "PARTITION CREATE/DELETE: NOT AVAILABLE",
            COLOR_MUTED,
        );
        return;
    };
    let total_mib = device.sector_count().saturating_mul(512) / (1024 * 1024);
    screen.draw_text(x + 22, y + 88, "AHCI DISK", COLOR_TEXT);
    draw_u64(screen, x + 92, y + 88, total_mib, &mut [0; 20], COLOR_TEXT);
    screen.draw_text(x + 126, y + 88, "MIB", COLOR_MUTED);

    let (file_count, used_bytes) = crate::myosfs::usage();
    screen.draw_text(x + 22, y + 108, "MYOSFS FILES", COLOR_MUTED);
    draw_u64(
        screen,
        x + 116,
        y + 108,
        file_count as u64,
        &mut [0; 20],
        COLOR_TEXT,
    );
    screen.draw_text(x + 138, y + 108, " / 32", COLOR_MUTED);
    screen.draw_text(x + 190, y + 108, "DATA BYTES", COLOR_MUTED);
    draw_u64(
        screen,
        x + 274,
        y + 108,
        used_bytes as u64,
        &mut [0; 20],
        COLOR_TEXT,
    );
    screen.draw_text(
        x + 22,
        y + 126,
        if crate::myosfs::is_persistent() {
            "FILESYSTEM: PERSISTENT MYOSFS"
        } else {
            "FILESYSTEM: RAM-ONLY"
        },
        COLOR_MUTED,
    );
    screen.draw_text(x + 22, y + 144, "FILE SLOT QUOTA", COLOR_MUTED);
    draw_memory_bar(
        screen,
        x + 22,
        y + 160,
        content_width,
        10,
        file_count,
        MAX_FILES,
    );
    screen.draw_text(x + 22, y + 188, "GPT PARTITION MAP", COLOR_ACCENT);
    screen.draw_text(
        x + 22,
        y + 202,
        "BLUE MYOSFS  AMBER OTHER  GRAY UNALLOCATED",
        COLOR_MUTED,
    );
    let map_x = x + 22;
    let map_y = y + 218;
    draw_rounded_rect(
        screen,
        map_x,
        map_y,
        content_width,
        12,
        5,
        COLOR_PANEL_LIGHT,
    );
    let sectors = device.sector_count().max(1);
    let mut partition_rows = 0usize;
    match gpt::enumerate(device, |partition| {
        let first = (u128::from(partition.first_lba) * content_width as u128 / u128::from(sectors))
            as usize;
        let end = (u128::from(partition.last_lba.saturating_add(1)) * content_width as u128
            / u128::from(sectors)) as usize;
        let is_myosfs = partition.type_guid == gpt::MYOSFS_TYPE_GUID;
        let color = if is_myosfs {
            (56, 189, 248)
        } else {
            (251, 191, 36)
        };
        screen.fill_rect(
            map_x + first.min(content_width),
            map_y + 1,
            end.saturating_sub(first)
                .min(content_width.saturating_sub(first)),
            10,
            color,
        );
        let row_y = y + 244 + partition_rows * 24;
        partition_rows += 1;
        if desktop.selected_partition == Some(partition.index) {
            draw_rounded_rect(
                screen,
                x + 14,
                row_y - 2,
                content_width.saturating_sub(28),
                22,
                4,
                (30, 64, 76),
            );
        }
        screen.draw_text(
            x + 22,
            row_y,
            if is_myosfs {
                "MYOSFS"
            } else {
                "OTHER PARTITION"
            },
            COLOR_TEXT,
        );
        draw_u64(
            screen,
            x + 158,
            row_y,
            partition.last_lba.saturating_sub(partition.first_lba) + 1,
            &mut [0; 20],
            COLOR_MUTED,
        );
        screen.draw_text(x + 218, row_y, "SECTORS", COLOR_MUTED);
    }) {
        Ok(0) => screen.draw_text(x + 22, y + 244, "NO PARTITIONS FOUND", COLOR_MUTED),
        Ok(_) => {}
        Err(error) => screen.draw_text(x + 22, y + 244, error, COLOR_MUTED),
    }
    if matches!(gpt::find_myosfs(device), Ok(Some(_))) {
        draw_rounded_rect(screen, x + width - 122, y + 48, 100, 30, 7, (14, 116, 144));
        screen.draw_text(x + width - 108, y + 59, "FORMAT", COLOR_TEXT);
    }
    draw_rounded_rect(screen, x + width - 332, y + 48, 98, 30, 7, (14, 116, 144));
    screen.draw_text(x + width - 318, y + 59, "CREATE", COLOR_TEXT);
    draw_rounded_rect(screen, x + width - 232, y + 48, 98, 30, 7, (127, 29, 29));
    screen.draw_text(x + width - 218, y + 59, "DELETE", COLOR_TEXT);
    screen.draw_text(
        x + 22,
        y + height - 58,
        "PARTITION CREATE/DELETE: NOT AVAILABLE",
        COLOR_MUTED,
    );
    if !desktop.files.message.is_empty() {
        screen.draw_text(x + 22, y + height - 36, desktop.files.message, COLOR_ACCENT);
    }
    if desktop.pending_format {
        draw_rounded_rect(
            screen,
            x + 24,
            y + 210,
            content_width.saturating_sub(48),
            84,
            9,
            (127, 29, 29),
        );
        screen.draw_text(x + 38, y + 226, "ERASE ALL MYOSFS FILES?", COLOR_TEXT);
        screen.draw_text(
            x + 38,
            y + 250,
            "PRESS Y TO CONFIRM OR N TO CANCEL",
            COLOR_TEXT,
        );
    }
    if let Some(action) = desktop.pending_partition_action {
        draw_rounded_rect(
            screen,
            x + 24,
            y + 210,
            content_width.saturating_sub(48),
            84,
            9,
            (127, 29, 29),
        );
        match action {
            PartitionAction::Create => {
                screen.draw_text(x + 38, y + 226, "CREATE GPT MYOSFS PARTITION?", COLOR_TEXT);
            }
            PartitionAction::Delete(_) => {
                screen.draw_text(x + 38, y + 226, "DELETE SELECTED GPT PARTITION?", COLOR_TEXT);
            }
        }
        screen.draw_text(
            x + 38,
            y + 250,
            "PRESS Y TO CONFIRM OR N TO CANCEL",
            COLOR_TEXT,
        );
    }
}

fn draw_settings(screen: &mut Framebuffer, desktop: &Desktop, x: usize, y: usize, width: usize) {
    draw_rounded_rect(
        screen,
        x + 2,
        y + 42,
        width.saturating_sub(4),
        370,
        8,
        (15, 23, 42),
    );
    screen.draw_text(x + 22, y + 58, "TUNER  /  DESKTOP LAYOUT", COLOR_ACCENT);
    let left_selected = desktop.layout_preset == LayoutPreset::ModernDock;
    let right_selected = desktop.layout_preset == LayoutPreset::ClassicPanel;
    let middle = x + width / 2;
    draw_rounded_rect(
        screen,
        x + 18,
        y + 82,
        width.saturating_sub(36),
        66,
        8,
        COLOR_PANEL,
    );
    screen.draw_text(x + 30, y + 88, "DESKTOP PRESET", COLOR_MUTED);
    draw_rounded_rect(
        screen,
        x + 26,
        y + 108,
        middle.saturating_sub(x + 34),
        30,
        6,
        if left_selected {
            (14, 116, 144)
        } else {
            COLOR_PANEL_LIGHT
        },
    );
    screen.draw_text(x + 38, y + 119, "MODERN DOCK", COLOR_TEXT);
    draw_rounded_rect(
        screen,
        middle + 4,
        y + 108,
        width.saturating_sub(width / 2 + 30),
        30,
        6,
        if right_selected {
            (14, 116, 144)
        } else {
            COLOR_PANEL_LIGHT
        },
    );
    screen.draw_text(middle + 16, y + 119, "CLASSIC PANEL", COLOR_TEXT);
    let rows = [
        ("DISPLAY", "FIXED FRAMEBUFFER MODE"),
        ("NETWORK", "NOT AVAILABLE - WAITING FOR PHASE 5"),
        ("BLUETOOTH", "NOT AVAILABLE - WAITING FOR PHASE 6"),
        ("DRIVER PACKAGES", "NOT AVAILABLE - WAITING FOR PHASE 5"),
        ("AI PERMISSIONS", "NOT AVAILABLE - WAITING FOR PHASE 9"),
    ];
    for (index, (label, status)) in rows.iter().enumerate() {
        let row_y = y + 158 + index * 40;
        draw_rounded_rect(
            screen,
            x + 18,
            row_y,
            width.saturating_sub(36),
            36,
            7,
            COLOR_PANEL,
        );
        screen.draw_text(x + 30, row_y + 5, label, COLOR_TEXT);
        screen.draw_text(x + 30, row_y + 20, status, COLOR_MUTED);
    }
}

fn draw_memory_bar(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    used: usize,
    total: usize,
) {
    draw_rounded_rect(screen, x, y, width, height, height / 2, COLOR_PANEL_LIGHT);
    if total == 0 {
        return;
    }
    let used_width = width.saturating_mul(used.min(total)) / total;
    if used_width != 0 {
        draw_rounded_rect(screen, x, y, used_width, height, height / 2, COLOR_ACCENT);
    }
}

fn draw_gradient_bar(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    used: usize,
    total: usize,
) {
    draw_rounded_rect(screen, x, y, width, height, height / 2, COLOR_PANEL_LIGHT);
    if total == 0 {
        return;
    }
    let used_width = width.saturating_mul(used.min(total)) / total;
    for column in 0..used_width {
        let mix = if used_width <= 1 {
            0
        } else {
            column * 255 / (used_width - 1)
        };
        let color = (
            ((56 * (255 - mix) + 167 * mix) / 255) as u8,
            ((189 * (255 - mix) + 139 * mix) / 255) as u8,
            ((248 * (255 - mix) + 250 * mix) / 255) as u8,
        );
        screen.fill_rect(x + column, y, 1, height, color);
    }
}

fn draw_cpu_sparkline(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    history: &[u8; CPU_HISTORY_LEN],
    count: usize,
    next: usize,
) {
    let count = count.min(CPU_HISTORY_LEN);
    if count == 0 || width == 0 || height < 2 {
        return;
    }
    let oldest = (next + CPU_HISTORY_LEN - count) % CPU_HISTORY_LEN;
    let mut previous = None;
    for sample in 0..count {
        let value = history[(oldest + sample) % CPU_HISTORY_LEN].min(100) as usize;
        let sample_x = x + sample * width.saturating_sub(1) / count.saturating_sub(1).max(1);
        let sample_y = y + height - 1 - value * height.saturating_sub(2) / 100;
        if let Some((previous_x, previous_y)) = previous {
            draw_line(
                screen,
                previous_x as i32,
                previous_y as i32,
                sample_x as i32,
                sample_y as i32,
                COLOR_ACCENT,
            );
        } else {
            screen.fill_rect(sample_x, sample_y, 2, 2, COLOR_ACCENT);
        }
        previous = Some((sample_x, sample_y));
    }
}

fn draw_line(screen: &mut Framebuffer, x0: i32, y0: i32, x1: i32, y1: i32, color: (u8, u8, u8)) {
    let (mut x, mut y) = (x0, y0);
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;
    loop {
        if x >= 0 && y >= 0 {
            screen.fill_rect(x as usize, y as usize, 2, 2, color);
        }
        if x == x1 && y == y1 {
            break;
        }
        let twice_error = 2 * error;
        if twice_error >= dy {
            error += dy;
            x += sx;
        }
        if twice_error <= dx {
            error += dx;
            y += sy;
        }
    }
}

fn draw_u64(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    value: u64,
    buffer: &mut [u8; 20],
    color: (u8, u8, u8),
) {
    let mut value = value;
    let mut cursor = buffer.len();
    loop {
        cursor -= 1;
        buffer[cursor] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let text = core::str::from_utf8(&buffer[cursor..]).expect("decimal digits are ASCII");
    screen.draw_text(x, y, text, color);
}

fn decimal_digits(mut value: u64) -> usize {
    let mut digits = 1;
    while value >= 10 {
        digits += 1;
        value /= 10;
    }
    digits
}

fn draw_rounded_rect(
    screen: &mut Framebuffer,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    radius: usize,
    color: (u8, u8, u8),
) {
    let radius = radius.min(width / 2).min(height / 2);
    for row in 0..height {
        let edge_y = if row < radius {
            radius - row
        } else if row >= height - radius {
            row - (height - radius - 1)
        } else {
            0
        };
        let mut inset = 0;
        while inset < radius
            && (radius - inset) * (radius - inset) + edge_y * edge_y > radius * radius
        {
            inset += 1;
        }
        screen.fill_rect(
            x + inset,
            y + row,
            width.saturating_sub(inset * 2),
            1,
            color,
        );
    }
}

fn collect_files(entries: &mut [FileEntry; MAX_FILES]) -> usize {
    let mut count = 0;
    vfs::list(|name, size| {
        if let Some(entry) = entries.get_mut(count) {
            entry.name[..name.len()].copy_from_slice(name.as_bytes());
            entry.name_len = name.len();
            entry.size = size;
            count += 1;
        }
    });
    count
}

fn file_buffer() -> Result<Vec<u8>, FsError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(MAX_FILE_SIZE)
        .map_err(|_| FsError::NoSpace)?;
    buffer.resize(MAX_FILE_SIZE, 0);
    Ok(buffer)
}

fn file_exists(target: &str) -> bool {
    let mut found = false;
    vfs::list(|name, _| found |= name == target);
    found
}

fn file_matches_location(name: &str, location: usize) -> bool {
    if location == 0 {
        return true;
    }
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    let Some(extension) = extension else {
        return false;
    };
    match location {
        1 => ["TXT", "MD", "CSV", "LOG"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext)),
        2 => ["PKG", "ELF", "ZIP"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext)),
        3 => ["MP3", "WAV", "OGG"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext)),
        4 => ["PNG", "JPG", "JPEG", "BMP", "PPM"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext)),
        5 => ["MP4", "AVI", "MKV"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext)),
        _ => false,
    }
}

fn file_type(name: &str) -> &'static str {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return "FILE";
    };
    if ["TXT", "MD", "CSV"]
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        "TEXT"
    } else if extension.eq_ignore_ascii_case("ELF") {
        "EXECUTABLE"
    } else if ["PNG", "JPG", "BMP"]
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        "IMAGE"
    } else if ["MP3", "WAV"]
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        "AUDIO"
    } else if ["MP4", "AVI"]
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        "VIDEO"
    } else {
        "FILE"
    }
}

fn app_glyph_color(app: App) -> (&'static str, (u8, u8, u8)) {
    match app {
        App::Terminal => (">", COLOR_ACCENT),
        App::Files => ("F", (52, 211, 153)),
        App::Tasks => ("M", (167, 139, 250)),
        App::Disks => ("D", (251, 191, 36)),
        App::Settings => ("S", (244, 114, 182)),
        App::Ai => ("AI", COLOR_ACCENT),
    }
}

fn fs_error_text(error: FsError) -> &'static str {
    match error {
        FsError::InvalidPath => "invalid path",
        FsError::NotFound => "file not found",
        FsError::FileTooLarge => "file too large",
        FsError::NoSpace => "MyOSFS is full",
        FsError::BufferTooSmall => "read buffer too small",
        FsError::IoError => "storage I/O error",
    }
}

fn toggle_cursor(screen: &mut Framebuffer, x: i32, y: i32) {
    const SHAPE: [u16; 12] = [
        0b00000001, 0b00000011, 0b00000111, 0b00001111, 0b00011111, 0b00111111, 0b01111111,
        0b01111111, 0b00011111, 0b00011000, 0b00101100, 0b00100110,
    ];
    for (row, bits) in SHAPE.iter().enumerate() {
        for column in 0..8 {
            if bits & (1 << column) != 0 {
                let pixel_x = x.saturating_add(column);
                let pixel_y = y.saturating_add(row as i32);
                if pixel_x >= 0 && pixel_y >= 0 {
                    screen.invert_pixel(pixel_x as usize, pixel_y as usize);
                }
            }
        }
    }
}
