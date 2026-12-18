//! The removal plan and its rules. Pure.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Standard,
    Advanced,
    Force,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Advanced => "advanced",
            Self::Force => "force",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "standard" => Some(Self::Standard),
            "advanced" => Some(Self::Advanced),
            "force" => Some(Self::Force),
            _ => None,
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Advanced => "Advanced",
            Self::Force => "Force",
        }
    }
    /// Manual removal without an uninstaller (Strategy C).
    pub const fn allows_manual(self) -> bool {
        !matches!(self, Self::Standard)
    }
    pub const fn allows_services(self) -> bool {
        !matches!(self, Self::Standard)
    }
    pub const fn allows_ownership_changes(self) -> bool {
        !matches!(self, Self::Standard)
    }
    pub const fn allows_delete_on_restart(self) -> bool {
        !matches!(self, Self::Standard)
    }
    pub const fn allows_termination(self) -> bool {
        matches!(self, Self::Force)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Official,
    Leftovers,
    Manual,
}

impl Strategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Leftovers => "leftovers",
            Self::Manual => "manual",
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Official => "official uninstaller",
            Self::Leftovers => "leftover review",
            Self::Manual => "manual removal",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Confirmed,
    High,
    Medium,
    Low,
    Shared,
    Protected,
}

impl Confidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Shared => "shared",
            Self::Protected => "protected",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "confirmed" => Self::Confirmed,
            "high" => Self::High,
            "medium" => Self::Medium,
            "low" => Self::Low,
            "shared" => Self::Shared,
            "protected" => Self::Protected,
            _ => return None,
        })
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirmed => "Confirmed",
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low (display only)",
            Self::Shared => "Shared (kept)",
            Self::Protected => "Protected (kept)",
        }
    }
    /// Confirmed and high items start selected; medium needs an individual choice; low,
    /// shared and protected are listed only.
    pub const fn selected_by_default(self) -> bool {
        matches!(self, Self::Confirmed | Self::High)
    }
    pub const fn selectable(self) -> bool {
        matches!(self, Self::Confirmed | Self::High | Self::Medium)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    File,
    Directory,
    RegistryKey,
    RegistryValue,
    Shortcut,
    Process,
    Service,
    ScheduledTask,
}

impl TargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::RegistryKey => "registry_key",
            Self::RegistryValue => "registry_value",
            Self::Shortcut => "shortcut",
            Self::Process => "process",
            Self::Service => "service",
            Self::ScheduledTask => "scheduled_task",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "file" => Self::File,
            "directory" => Self::Directory,
            "registry_key" => Self::RegistryKey,
            "registry_value" => Self::RegistryValue,
            "shortcut" => Self::Shortcut,
            "process" => Self::Process,
            "service" => Self::Service,
            "scheduled_task" => Self::ScheduledTask,
            _ => return None,
        })
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Directory => "Folder",
            Self::RegistryKey => "Registry key",
            Self::RegistryValue => "Registry value",
            Self::Shortcut => "Shortcut",
            Self::Process => "Running program",
            Self::Service => "Service",
            Self::ScheduledTask => "Scheduled task",
        }
    }
    /// Order of execution: stop programs first and the tasks that would start them again,
    /// then files, then registry.
    pub const fn order(self) -> u8 {
        match self {
            Self::Process => 0,
            Self::Service => 1,
            Self::ScheduledTask => 2,
            Self::Shortcut => 3,
            Self::File => 4,
            Self::Directory => 5,
            Self::RegistryValue => 6,
            Self::RegistryKey => 7,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Move to quarantine (files, folders, shortcuts): restorable.
    Quarantine,
    /// Delete after a backup (registry, scheduled tasks): restorable.
    Delete,
    /// Ask to close (processes) or stop (services).
    Stop,
    /// Listed only.
    Skip,
}

impl Action {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quarantine => "quarantine",
            Self::Delete => "delete",
            Self::Stop => "stop",
            Self::Skip => "skip",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "quarantine" => Self::Quarantine,
            "delete" => Self::Delete,
            "stop" => Self::Stop,
            "skip" => Self::Skip,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub kind: TargetKind,
    /// A path, a registry path (`HKEY_…\…` or `HKEY_…\… [value: name]`), a process id, a
    /// service name or a scheduled task's full path (`\Folder\Name`).
    pub target: String,
    pub confidence: Confidence,
    pub action: Action,
    pub evidence: Vec<String>,
    pub size: Option<u64>,
    pub selected: bool,
    /// Why the item is listed only, if it is.
    pub note: Option<String>,
}

impl PlanItem {
    pub fn new(kind: TargetKind, target: impl Into<String>, confidence: Confidence, evidence: Vec<String>) -> Self {
        let action = if !confidence.selectable() {
            Action::Skip
        } else {
            match kind {
                TargetKind::File | TargetKind::Directory | TargetKind::Shortcut => Action::Quarantine,
                TargetKind::RegistryKey | TargetKind::RegistryValue => Action::Delete,
                // Deleted after its definition is saved: restorable.
                TargetKind::ScheduledTask => Action::Delete,
                TargetKind::Process | TargetKind::Service => Action::Stop,
            }
        };
        Self { kind, target: target.into(), confidence, action, evidence, size: None, selected: confidence.selected_by_default(), note: None }
    }

    pub fn excluded(mut self, note: impl Into<String>, confidence: Confidence) -> Self {
        self.confidence = confidence;
        self.action = Action::Skip;
        self.selected = false;
        self.note = Some(note.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub application_id: Option<i64>,
    pub application_name: String,
    pub mode: Mode,
    pub strategy: Strategy,
    pub items: Vec<PlanItem>,
}

impl Plan {
    /// Selects or clears one item, enforcing the confidence and mode rules.
    pub fn select(&mut self, index: usize, selected: bool) -> Result<(), String> {
        let mode = self.mode;
        let item = self.items.get_mut(index).ok_or("no such item")?;
        if selected {
            if !item.confidence.selectable() || item.action == Action::Skip {
                return Err(format!(
                    "{} items are listed for information only{}",
                    item.confidence.as_str(),
                    item.note.as_deref().map(|n| format!(": {n}")).unwrap_or_default()
                ));
            }
            if item.kind == TargetKind::Service && !mode.allows_services() {
                return Err("stopping services needs Advanced or Force mode".into());
            }
        }
        item.selected = selected;
        Ok(())
    }

    pub fn selected(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|i| i.selected && i.action != Action::Skip)
    }

    pub fn selected_bytes(&self) -> u64 {
        self.selected().filter_map(|i| i.size).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(mode: Mode) -> Plan {
        Plan {
            application_id: None,
            application_name: "X".into(),
            mode,
            strategy: Strategy::Manual,
            items: vec![
                PlanItem::new(TargetKind::Directory, r"C:\T\X", Confidence::Confirmed, vec![]),
                PlanItem::new(TargetKind::Directory, r"C:\T\Data\X", Confidence::Medium, vec![]),
                PlanItem::new(TargetKind::Directory, r"C:\T\Common", Confidence::Low, vec![]),
                PlanItem::new(TargetKind::Directory, r"C:\T\Shared", Confidence::Shared, vec![]),
                PlanItem::new(TargetKind::Service, "XSvc", Confidence::High, vec![]),
            ],
        }
    }

    #[test]
    fn confidence_decides_what_can_be_selected() {
        let mut p = plan(Mode::Advanced);
        assert!(p.items[0].selected);
        assert!(!p.items[1].selected, "medium needs an individual choice");
        p.select(1, true).unwrap();
        assert!(p.select(2, true).is_err(), "low is display only");
        assert!(p.select(3, true).is_err(), "shared is excluded");
        assert_eq!(p.items[3].action, Action::Skip);
        p.select(0, false).unwrap();
        assert_eq!(p.selected().count(), 2);
    }

    #[test]
    fn modes_gate_capabilities() {
        let mut p = plan(Mode::Standard);
        p.items[4].selected = false;
        assert!(p.select(4, true).is_err());
        assert!(!Mode::Standard.allows_manual());
        assert!(Mode::Advanced.allows_delete_on_restart());
        assert!(!Mode::Advanced.allows_termination());
        assert!(Mode::Force.allows_termination());
        let excluded = PlanItem::new(TargetKind::File, "a", Confidence::Confirmed, vec![]).excluded("outside the isolation folder", Confidence::Protected);
        assert!(!excluded.selected);
        assert_eq!(excluded.action, Action::Skip);
    }
}
