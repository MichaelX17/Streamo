// SPDX-License-Identifier: GPL-3.0-only
//! Responsive `SizeClass` breakpoints for Streamo's GPUI workspace chrome.
//!
//! Centralizes width-dependent layout adaptation (`Large`, `Medium`, `Narrow`,
//! `Tight`) per `docs/DESIGN_BIBLE.md` §4.3.

/// Full desktop studio layout (all TopBar labels, active scene pill, full telemetry).
pub const BP_LARGE: f32 = 1280.0;
/// Medium viewport (compact TopBar labels while preserving core controls).
pub const BP_MEDIUM: f32 = 960.0;
/// Narrow viewport (hide secondary pills and abbreviate chrome).
pub const BP_NARROW: f32 = 720.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SizeClass {
    Tight,
    Narrow,
    Medium,
    Large,
}

impl SizeClass {
    #[inline]
    pub fn from_width(width: f32) -> Self {
        if width >= BP_LARGE {
            Self::Large
        } else if width >= BP_MEDIUM {
            Self::Medium
        } else if width >= BP_NARROW {
            Self::Narrow
        } else {
            Self::Tight
        }
    }

    /// Whether the TopBar shows full text labels on secondary pills (e.g., Snap, Scene pill).
    #[inline]
    pub fn show_topbar_labels(self) -> bool {
        self >= Self::Medium
    }

    /// Whether the TopBar has room for the center active-scene indicator when idle.
    #[inline]
    pub fn show_scene_pill(self) -> bool {
        self >= Self::Large
    }

    /// Whether the StatusBar hides non-critical labels to protect stage telemetry.
    #[inline]
    pub fn compact_status(self) -> bool {
        self <= Self::Narrow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_class_thresholds() {
        assert_eq!(SizeClass::from_width(1440.0), SizeClass::Large);
        assert_eq!(SizeClass::from_width(1280.0), SizeClass::Large);
        assert_eq!(SizeClass::from_width(1040.0), SizeClass::Medium);
        assert_eq!(SizeClass::from_width(960.0), SizeClass::Medium);
        assert_eq!(SizeClass::from_width(800.0), SizeClass::Narrow);
        assert_eq!(SizeClass::from_width(720.0), SizeClass::Narrow);
        assert_eq!(SizeClass::from_width(700.0), SizeClass::Tight);
        assert!(SizeClass::Large.show_scene_pill());
        assert!(!SizeClass::Medium.show_scene_pill());
        assert!(SizeClass::Medium.show_topbar_labels());
        assert!(!SizeClass::Narrow.show_topbar_labels());
        assert!(!SizeClass::Medium.compact_status());
        assert!(SizeClass::Narrow.compact_status());
        assert!(SizeClass::Tight.compact_status());
    }
}
