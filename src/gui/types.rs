#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum LayoutPreset {
    ModernDock,
    ClassicPanel,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum App {
    Terminal,
    Files,
    Tasks,
    Disks,
    Settings,
    Ai,
}

impl App {
    pub(super) const fn index(self) -> usize {
        match self {
            Self::Terminal => 0,
            Self::Files => 1,
            Self::Tasks => 2,
            Self::Disks => 3,
            Self::Settings => 4,
            Self::Ai => 5,
        }
    }
}
