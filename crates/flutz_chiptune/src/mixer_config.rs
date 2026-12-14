//! Per-channel mixer strip settings for loaded NSF content, kept separately for each render mode.
//!
//! - Enhanced strips start at [`PanLayout::SPREAD`] (NSFPlay "Spread Pan" positions converted to
//!   `flutz_mixer`'s constant-power law with the same left/right ratio) unless the file saved its
//!   own Enhanced settings.
//! - Authentic output is one hardware-mixed mono stream, so every Authentic strip is forced to
//!   centre and its pan cannot be changed.
//! - Switching modes swaps sets; it never discards the other mode's settings.
//! - [`ChiptuneMixerConfig::reset_to_defaults`] (the mixer `HW` button) restores the active mode's
//!   defaults for every strip and for its master section ([`MasterDefaults`], which a host may
//!   replace).

use flutz_mixer::{MasterControls, MixerStripControls};
use nes_hardware::{ChannelId, ChipId};
use nes_render_enhanced::{constant_power_position, PanLayout};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenderMode {
    Authentic,
    Enhanced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixerConfigError {
    /// A pan position is not finite or lies outside -1.0..=1.0.
    InvalidPanLayout,
    /// The channel has no strip in the loaded content.
    UnknownChannel(ChannelId),
}

impl std::fmt::Display for MixerConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPanLayout => f.write_str("pan positions must be finite and within -1..=1"),
            Self::UnknownChannel(channel) => write!(f, "no mixer strip for {channel}"),
        }
    }
}

impl std::error::Error for MixerConfigError {}

/// One mixer strip: the hardware channel it carries and its current controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChipStrip {
    pub channel: ChannelId,
    pub controls: MixerStripControls,
}

/// Master section for one render mode: the mixer's master controls plus the master pan stored in
/// the FNS master record. `Default` is flat (0 dB, no FX, centred); see [`Self::default_for`] for
/// the per-mode hardware defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChiptuneMaster {
    pub controls: MasterControls,
    pub pan: f64,
}

impl ChiptuneMaster {
    /// The built-in master for each mode, used unless [`MasterDefaults`] replaces it. Authentic
    /// is flat. Enhanced adds 5 % reverb, 10 % chorus and +3.5 / +4.5 / +5.5 dB low / mid /
    /// high EQ.
    pub fn default_for(mode: RenderMode) -> Self {
        match mode {
            RenderMode::Authentic => Self::default(),
            RenderMode::Enhanced => Self {
                controls: MasterControls {
                    reverb: 5.0,
                    chorus: 10.0,
                    eq_low_db: 3.5,
                    eq_mid_db: 4.5,
                    eq_high_db: 5.5,
                    ..MasterControls::default()
                },
                pan: 0.0,
            },
        }
    }
}

/// The master section each render mode starts with and the mixer `HW` button returns to. A host
/// can replace the built-in values ([`ChiptuneMaster::default_for`]), for example from user
/// preferences.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasterDefaults {
    pub authentic: ChiptuneMaster,
    pub enhanced: ChiptuneMaster,
}

impl Default for MasterDefaults {
    fn default() -> Self {
        Self {
            authentic: ChiptuneMaster::default_for(RenderMode::Authentic),
            enhanced: ChiptuneMaster::default_for(RenderMode::Enhanced),
        }
    }
}

impl MasterDefaults {
    pub fn for_mode(&self, mode: RenderMode) -> ChiptuneMaster {
        match mode {
            RenderMode::Authentic => self.authentic,
            RenderMode::Enhanced => self.enhanced,
        }
    }
}

/// Strip controls for every channel of the loaded content, in [`ChipId`] then channel order.
#[derive(Clone, Debug, PartialEq)]
pub struct ChiptuneMixerConfig {
    mode: RenderMode,
    layout: PanLayout,
    channels: Vec<ChannelId>,
    authentic: Vec<MixerStripControls>,
    enhanced: Vec<MixerStripControls>,
    masters: [ChiptuneMaster; 2],
    master_defaults: MasterDefaults,
}

impl ChiptuneMixerConfig {
    /// Builds strips for the APU plus each declared expansion chip, using [`PanLayout::SPREAD`].
    pub fn load(expansions: &[ChipId], mode: RenderMode) -> Self {
        Self::build(expansions, mode, PanLayout::SPREAD)
    }

    /// Like [`Self::load`] with a custom Enhanced default layout.
    pub fn with_layout(
        expansions: &[ChipId],
        mode: RenderMode,
        layout: PanLayout,
    ) -> Result<Self, MixerConfigError> {
        if !layout.is_valid() {
            return Err(MixerConfigError::InvalidPanLayout);
        }
        Ok(Self::build(expansions, mode, layout))
    }

    fn build(expansions: &[ChipId], mode: RenderMode, layout: PanLayout) -> Self {
        let channels: Vec<ChannelId> = ChipId::ALL
            .into_iter()
            .filter(|&chip| chip == ChipId::Apu || expansions.contains(&chip))
            .flat_map(|chip| (0..chip.channel_count()).map(move |i| ChannelId::new(chip, i)))
            .collect();
        let authentic = vec![MixerStripControls::default(); channels.len()];
        let enhanced = channels
            .iter()
            .map(|&channel| enhanced_default(&layout, channel))
            .collect();
        let master_defaults = MasterDefaults::default();
        Self {
            mode,
            layout,
            channels,
            authentic,
            enhanced,
            masters: [master_defaults.authentic, master_defaults.enhanced],
            master_defaults,
        }
    }

    /// Replaces the masters each mode starts with and `HW` returns to, and sets both masters to
    /// them. Apply file settings afterwards.
    pub fn set_master_defaults(&mut self, defaults: MasterDefaults) {
        self.master_defaults = defaults;
        self.masters = [defaults.authentic, defaults.enhanced];
    }

    pub fn master_defaults(&self) -> MasterDefaults {
        self.master_defaults
    }

    pub fn mode(&self) -> RenderMode {
        self.mode
    }

    /// Selects the active set. Selecting Enhanced restores its pans; Authentic is always centred.
    pub fn set_mode(&mut self, mode: RenderMode) {
        self.mode = mode;
    }

    pub fn layout(&self) -> &PanLayout {
        &self.layout
    }

    /// Active strips in channel order.
    pub fn strips(&self) -> Vec<ChipStrip> {
        self.channels
            .iter()
            .zip(self.set(self.mode))
            .map(|(&channel, &controls)| ChipStrip { channel, controls })
            .collect()
    }

    /// Active controls for one channel.
    pub fn controls(&self, channel: ChannelId) -> Option<MixerStripControls> {
        self.controls_for(self.mode, channel)
    }

    pub fn controls_for(&self, mode: RenderMode, channel: ChannelId) -> Option<MixerStripControls> {
        let index = self.index(channel).ok()?;
        Some(self.set(mode)[index])
    }

    /// User edit of the active set. In Authentic, pan is kept at centre.
    pub fn set_controls(
        &mut self,
        channel: ChannelId,
        controls: MixerStripControls,
    ) -> Result<(), MixerConfigError> {
        self.set_controls_for(self.mode, channel, controls)
    }

    /// Edits one mode's set, for example when applying settings saved in a file. In Authentic,
    /// pan is kept at centre.
    pub fn set_controls_for(
        &mut self,
        mode: RenderMode,
        channel: ChannelId,
        mut controls: MixerStripControls,
    ) -> Result<(), MixerConfigError> {
        let index = self.index(channel)?;
        if mode == RenderMode::Authentic {
            controls.pan = 0.0;
        }
        self.set_mut(mode)[index] = controls;
        Ok(())
    }

    /// Active master section.
    pub fn master(&self) -> ChiptuneMaster {
        self.master_for(self.mode)
    }

    pub fn master_for(&self, mode: RenderMode) -> ChiptuneMaster {
        self.masters[master_index(mode)]
    }

    /// Whether the active mode's strips match hardware defaults and its master matches
    /// [`Self::master_defaults`].
    pub fn is_hardware_default(&self) -> bool {
        let strips_are_default = self.channels.iter().enumerate().all(|(index, &channel)| {
            let controls = match self.mode {
                RenderMode::Authentic => MixerStripControls::default(),
                RenderMode::Enhanced => enhanced_default(&self.layout, channel),
            };
            self.set(self.mode)[index] == controls
        });
        strips_are_default && self.master() == self.master_defaults.for_mode(self.mode)
    }

    /// User edit of the active master section.
    pub fn set_master(&mut self, master: ChiptuneMaster) {
        self.set_master_for(self.mode, master);
    }

    /// Edits one mode's master section, for example when applying settings saved in a file.
    pub fn set_master_for(&mut self, mode: RenderMode, master: ChiptuneMaster) {
        self.masters[master_index(mode)] = master;
    }

    /// The mixer `HW` button: every strip of the active set returns to that mode's defaults
    /// (volume, pan, mute/solo, FX), spread pans in Enhanced and centre in Authentic, and the
    /// active master section returns to [`Self::master_defaults`]. The other mode's settings are
    /// untouched.
    pub fn reset_to_defaults(&mut self) {
        let defaults: Vec<MixerStripControls> = match self.mode {
            RenderMode::Authentic => vec![MixerStripControls::default(); self.channels.len()],
            RenderMode::Enhanced => self
                .channels
                .iter()
                .map(|&channel| enhanced_default(&self.layout, channel))
                .collect(),
        };
        let mode = self.mode;
        self.set_mut(mode).copy_from_slice(&defaults);
        self.masters[master_index(mode)] = self.master_defaults.for_mode(mode);
    }

    fn index(&self, channel: ChannelId) -> Result<usize, MixerConfigError> {
        self.channels
            .iter()
            .position(|&c| c == channel)
            .ok_or(MixerConfigError::UnknownChannel(channel))
    }

    fn set(&self, mode: RenderMode) -> &[MixerStripControls] {
        match mode {
            RenderMode::Authentic => &self.authentic,
            RenderMode::Enhanced => &self.enhanced,
        }
    }

    fn set_mut(&mut self, mode: RenderMode) -> &mut [MixerStripControls] {
        match mode {
            RenderMode::Authentic => &mut self.authentic,
            RenderMode::Enhanced => &mut self.enhanced,
        }
    }
}

fn master_index(mode: RenderMode) -> usize {
    match mode {
        RenderMode::Authentic => 0,
        RenderMode::Enhanced => 1,
    }
}

fn enhanced_default(layout: &PanLayout, channel: ChannelId) -> MixerStripControls {
    MixerStripControls {
        pan: constant_power_position(layout.pan(channel).unwrap_or(0.0)),
        ..MixerStripControls::default()
    }
}
