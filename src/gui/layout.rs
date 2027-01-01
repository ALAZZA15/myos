use super::{App, LayoutPreset, APP_MENU_BUTTON_X, DESKTOP_APPS};

pub(super) fn dock_app_at(x: i32, width: usize, preset: LayoutPreset) -> Option<App> {
    let (start, button, gap) = dock_geometry(width, preset);
    let offset = x - start as i32;
    if offset < 0 || offset >= (DESKTOP_APPS.len() * (button + gap) - gap) as i32 {
        return None;
    }
    let index = offset as usize / (button + gap);
    if offset as usize % (button + gap) >= button {
        return None;
    }
    DESKTOP_APPS.get(index).copied()
}

pub(super) fn desktop_app_at(x: i32, y: i32) -> Option<App> {
    if !(28..124).contains(&x) || y < 78 || y >= 78 + 6 * 82 {
        return None;
    }
    match (y - 78) / 82 {
        0 => Some(App::Terminal),
        1 => Some(App::Files),
        2 => Some(App::Tasks),
        3 => Some(App::Disks),
        4 => Some(App::Settings),
        5 => Some(App::Ai),
        _ => None,
    }
}

pub(super) fn app_menu_app_at(x: i32, y: i32) -> Option<App> {
    let left = APP_MENU_BUTTON_X as i32;
    let top = 44;
    if !(left..left + 178).contains(&x) || !(top..top + 6 * 26 + 8).contains(&y) {
        return None;
    }
    let row = ((y - top - 4) / 26) as usize;
    DESKTOP_APPS.get(row).copied()
}

pub(super) fn dock_geometry(width: usize, preset: LayoutPreset) -> (usize, usize, usize) {
    let (button, gap) = match preset {
        LayoutPreset::ModernDock => (48, 8),
        LayoutPreset::ClassicPanel => (42, 5),
    };
    let total = DESKTOP_APPS.len() * button + (DESKTOP_APPS.len() - 1) * gap;
    let start = match preset {
        LayoutPreset::ModernDock => width.saturating_sub(total) / 2,
        LayoutPreset::ClassicPanel => 54.min(width.saturating_sub(total)),
    };
    (start, button, gap)
}
