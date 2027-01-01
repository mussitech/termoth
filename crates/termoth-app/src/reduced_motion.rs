//! Whether motion is reduced: the system's setting, unless the person chose in Termoth.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// What was chosen in Termoth. Saved as `true`, `false` or `"system"`, since a saved choice is
/// never cleared by leaving it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionChoice {
    System,
    On,
    Off,
}

impl MotionChoice {
    /// What the setting offers: following the system only where the system is asked.
    #[must_use]
    pub const fn options(system: Option<bool>) -> &'static [Self] {
        match system {
            Some(_) => &[Self::System, Self::On, Self::Off],
            None => &[Self::On, Self::Off],
        }
    }

    /// The option that stands for what is in effect.
    #[must_use]
    pub fn shown(choice: Option<Self>, system: Option<bool>) -> Self {
        match (choice, system) {
            (Some(Self::On), _) => Self::On,
            (Some(Self::Off), _) => Self::Off,
            (_, Some(_)) => Self::System,
            (_, None) => Self::Off,
        }
    }

    /// `system` is `None` where the system is not asked.
    #[must_use]
    pub fn reduced(choice: Option<Self>, system: Option<bool>) -> bool {
        match choice {
            Some(Self::On) => true,
            Some(Self::Off) => false,
            Some(Self::System) | None => system.unwrap_or(false),
        }
    }
}

impl Serialize for MotionChoice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::System => serializer.serialize_str("system"),
            Self::On => serializer.serialize_bool(true),
            Self::Off => serializer.serialize_bool(false),
        }
    }
}

/// A damaged value counts as never chosen instead of failing the file.
pub fn saved_motion<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<MotionChoice>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_bool() {
        Some(true) => Some(MotionChoice::On),
        Some(false) => Some(MotionChoice::Off),
        None => (value.as_str() == Some("system")).then_some(MotionChoice::System),
    })
}
