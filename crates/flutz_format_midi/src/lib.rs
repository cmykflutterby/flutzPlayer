use flutz_formats::{
    BackendKind, ContentKind, FormatDescriptor, FormatRegistry, MasteringCapability,
};

pub const MIDI_FORMAT: FormatDescriptor = FormatDescriptor {
    id: "midi",
    friendly_name: "MIDI sequence",
    extensions: &["mid", "midi"],
    wrapped_extensions: &[],
    content_kind: ContentKind::Midi,
    backend: BackendKind::Midi,
    mastering: MasteringCapability::MidiMastering,
    supports_metadata: true,
    supports_looping: true,
};

pub const FMID_FORMAT: FormatDescriptor = FormatDescriptor {
    id: "fmid",
    friendly_name: "Flutz MIDI project",
    extensions: &[],
    wrapped_extensions: &["fmid"],
    content_kind: ContentKind::Fmid,
    backend: BackendKind::Fmid,
    mastering: MasteringCapability::MidiMastering,
    supports_metadata: true,
    supports_looping: true,
};

pub const MIDI_FORMATS: &[FormatDescriptor] = &[MIDI_FORMAT, FMID_FORMAT];

pub fn register_midi_formats(registry: &mut FormatRegistry) {
    registry.register_many(MIDI_FORMATS);
}
