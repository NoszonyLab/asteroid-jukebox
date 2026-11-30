//! How `jukebox-guard` says why it did not start Soloist: numbers Soloist does
//! not use itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// It is not in its group.
    Group = 120,
    /// The packets of the group are not filtered.
    Rules = 121,
    /// The system calls are not filtered.
    Filter = 122,
    /// TCP Fast Open would let in what the rules stop.
    FastOpen = 123,
    /// All of that holds, but Soloist could not be started.
    Start = 124,
}

impl Exit {
    #[allow(dead_code)]
    pub fn of(code: i32) -> Option<Self> {
        [
            Self::Group,
            Self::Rules,
            Self::Filter,
            Self::FastOpen,
            Self::Start,
        ]
        .into_iter()
        .find(|exit| *exit as i32 == code)
    }

    /// Shown to the user.
    #[allow(dead_code)]
    pub fn name(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Rules => "rules",
            Self::Filter => "filter",
            Self::FastOpen => "fastopen",
            Self::Start => "start",
        }
    }
}
