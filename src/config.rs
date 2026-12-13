//! Persistent user settings for Surround 5.1 and conversion to shared-memory DSP snapshot.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use surround51_apo::shared::{DspSnapshot, ModeCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum UpmixMode {
    /// Mirrors Front L/R cleanly to Rear/Surround L/R, adds Center, and low-passes LFE.
    AllChannelStereo = 0,
    /// Constant-power Mid/Side matrix with adjustable center width and all-pass rear decorrelation.
    SurroundMatrix = 1,
    /// Passes discrete 5.1/7.1 audio untouched when detected; otherwise applies All-Channel Stereo.
    Auto = 2,
}

impl UpmixMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllChannelStereo => "All-Channel Stereo",
            Self::SurroundMatrix => "Surround Matrix",
            Self::Auto => "Auto 5.1 / 7.1",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::AllChannelStereo => {
                "Mirrors stereo cleanly across all front and surround speakers with a centered vocal channel and subwoofer crossover."
            }
            Self::SurroundMatrix => {
                "Constant-power Mid/Side matrix with adjustable center width, asymmetric all-pass rear decorrelation, and LFE crossover."
            }
            Self::Auto => {
                "Passes true discrete 5.1/7.1 movies, games, and music straight through, and switches cleanly to All-Channel Stereo for 2.0 apps."
            }
        }
    }

    pub fn to_mode_code(self) -> ModeCode {
        match self {
            Self::AllChannelStereo => ModeCode::AllChannelStereo,
            Self::SurroundMatrix => ModeCode::SurroundMatrix,
            Self::Auto => ModeCode::Auto,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub enabled: bool,
    pub mode: UpmixMode,
    /// Center channel gain (0.0..=1.5, default 0.70).
    pub center_gain: f32,
    /// Subwoofer LFE gain (0.0..=1.5, default 1.00).
    pub lfe_gain: f32,
    /// Surround/Rear L/R gain (0.0..=1.5, default 1.00).
    pub surround_gain: f32,
    /// Subwoofer low-pass crossover frequency in Hz (60.0..=150.0, default 90.0).
    pub lfe_crossover_hz: f32,
    /// Constant-power Mid/Side front width in Surround Matrix mode (0.0..=1.0, default 0.50).
    pub center_width: f32,
    /// High-pass filter satellites at the LFE crossover frequency to prevent low-end distortion.
    pub bass_management: bool,
    /// User-chosen multi-channel endpoint when multiple 5.1/7.1 devices are present.
    pub selected_endpoint_id: Option<String>,
    /// Endpoint where the APO was last installed (used to detect Windows Update resets).
    pub installed_endpoint_id: Option<String>,
    /// Start minimized in the system tray when Windows boots.
    pub launch_at_startup: bool,
    /// Hide to system tray instead of exiting when closing the window.
    pub close_to_tray: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: UpmixMode::AllChannelStereo,
            center_gain: 0.70,
            lfe_gain: 1.00,
            surround_gain: 1.00,
            lfe_crossover_hz: 90.0,
            center_width: 0.50,
            bass_management: false,
            selected_endpoint_id: None,
            installed_endpoint_id: None,
            launch_at_startup: true,
            close_to_tray: true,
        }
    }
}

impl AppConfig {
    pub fn path() -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("", "", "Surround51")?;
        Some(dirs.config_dir().join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        serde_json::from_slice::<Self>(&bytes)
            .map(Self::sanitized)
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(&path, json);
        }
    }

    pub fn sanitized(mut self) -> Self {
        self.center_gain = self.center_gain.clamp(0.0, 1.5);
        self.lfe_gain = self.lfe_gain.clamp(0.0, 1.5);
        self.surround_gain = self.surround_gain.clamp(0.0, 1.5);
        self.lfe_crossover_hz = self.lfe_crossover_hz.clamp(40.0, 200.0);
        self.center_width = self.center_width.clamp(0.0, 1.0);
        self
    }

    pub fn reset_tuning(&mut self) {
        let d = Self::default();
        self.center_gain = d.center_gain;
        self.lfe_gain = d.lfe_gain;
        self.surround_gain = d.surround_gain;
        self.lfe_crossover_hz = d.lfe_crossover_hz;
        self.center_width = d.center_width;
        self.bass_management = d.bass_management;
    }

    pub fn to_snapshot(&self) -> DspSnapshot {
        DspSnapshot {
            enabled: self.enabled,
            mode: self.mode.to_mode_code(),
            center_gain: self.center_gain,
            lfe_gain: self.lfe_gain,
            surround_gain: self.surround_gain,
            lfe_crossover_hz: self.lfe_crossover_hz,
            center_width: self.center_width,
            bass_management: self.bass_management,
        }
    }
}
