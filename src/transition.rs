//! Transitions between tracks: gapless playback or a fixed-length crossfade.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TransitionMode {
    /// Gapless: the next track starts the moment the current one ends.
    #[default]
    Off,
    /// A fixed-length crossfade at the end of every track.
    // (settings written by older versions may still say "Automix")
    #[serde(alias = "Automix")]
    Crossfade,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition {
    pub mode: TransitionMode,
    /// Crossfade length in seconds.
    pub seconds: f32,
}

// ------------------------------------------------------------------- plan

/// When and how to move from the current track to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    /// Position in the current track at which the next one starts.
    pub start_at: f64,
    /// Fade length in seconds; 0 = gapless cut when the track ends.
    pub fade: f32,
}

/// The gains of the outgoing and the incoming track `progress` (0‥1) into a crossfade: equal
/// power, so the sum sounds as loud throughout.
pub fn equal_power(progress: f32) -> (f32, f32) {
    let angle = progress.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

pub fn plan(transition: Transition, cur_duration: f64) -> Plan {
    let gapless = Plan { start_at: cur_duration, fade: 0.0 };
    if cur_duration <= 0.0 {
        return gapless;
    }
    match transition.mode {
        TransitionMode::Off => gapless,
        TransitionMode::Crossfade => {
            let fade = transition.seconds.min((cur_duration / 3.0) as f32).max(0.0);
            Plan { start_at: cur_duration - f64::from(fade), fade }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossfade_starts_before_the_end() {
        let t = Transition { mode: TransitionMode::Crossfade, seconds: 6.0 };
        let p = plan(t, 200.0);
        assert_eq!((p.start_at, p.fade), (194.0, 6.0));
        // short tracks never fade longer than a third of their length
        assert_eq!(plan(t, 9.0).fade, 3.0);
        let off = Transition { mode: TransitionMode::Off, seconds: 6.0 };
        assert_eq!(plan(off, 200.0).fade, 0.0);
    }

    #[test]
    fn crossfades_keep_the_power() {
        for p in [0.0, 0.25, 0.5, 0.9, 1.0] {
            let (out, inn) = equal_power(p);
            assert!((out * out + inn * inn - 1.0).abs() < 1e-5);
        }
        assert_eq!(equal_power(0.0), (1.0, 0.0));
        assert!(equal_power(1.0).0.abs() < 1e-6);
    }

    #[test]
    fn old_automix_setting_still_loads() {
        let mode: TransitionMode = serde_json::from_str("\"Automix\"").unwrap();
        assert_eq!(mode, TransitionMode::Crossfade);
    }
}
