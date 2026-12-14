use crate::{MasterTick, Ratio};

/// Observable APU generator state shared by Authentic and Enhanced renderers.
///
/// `frequency` is the generator's exact clock rate: pulse/triangle fundamental frequency, noise
/// shift-register clock, or DMC output-unit clock. `onset` marks the most recent phase reset or
/// transition into an active gate. `volume_step` is the pulse/noise volume setting or the
/// triangle/DMC DAC level, according to the channel's hardware semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApuGeneratorState {
    /// Exact generator clock rate, or `None` until a period or snapshot is observed.
    pub frequency: Option<Ratio>,
    /// Most recent phase reset or transition into an active gate.
    pub onset: Option<MasterTick>,
    /// Pulse/noise volume setting or triangle/DMC DAC level.
    pub volume_step: u16,
    /// Current semantic gate state.
    pub gate: bool,
}

/// Observable VRC6 generator state shared by Authentic and Enhanced renderers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Vrc6GeneratorState {
    /// Exact pulse or saw fundamental frequency, or `None` until a period is observed.
    pub frequency: Option<Ratio>,
    /// Most recent phase reset or transition into an active gate.
    pub onset: Option<MasterTick>,
    /// Pulse volume setting or saw DAC level.
    pub volume_step: u16,
    /// Current semantic gate state.
    pub gate: bool,
}
