use flutz_formats::{
    BackendKind, ContentKind, FormatDescriptor, FormatRegistry, MasteringCapability,
};

pub const NSF_FORMATS: &[FormatDescriptor] = &[
    FormatDescriptor {
        id: "nsf",
        friendly_name: "Nintendo Sound Format",
        extensions: &["nsf"],
        wrapped_extensions: &[],
        content_kind: ContentKind::Chiptune,
        backend: BackendKind::Nsf,
        mastering: MasteringCapability::None,
        supports_metadata: true,
        supports_looping: true,
    },
    FormatDescriptor {
        id: "nsfe",
        friendly_name: "Extended Nintendo Sound Format",
        extensions: &["nsfe"],
        wrapped_extensions: &[],
        content_kind: ContentKind::Chiptune,
        backend: BackendKind::Nsf,
        mastering: MasteringCapability::None,
        supports_metadata: true,
        supports_looping: true,
    },
    FormatDescriptor {
        id: "fns",
        friendly_name: "Flutz chiptune project",
        extensions: &[],
        wrapped_extensions: &["fns"],
        content_kind: ContentKind::Chiptune,
        backend: BackendKind::Nsf,
        mastering: MasteringCapability::None,
        supports_metadata: true,
        supports_looping: true,
    },
];

pub fn register_nsf_formats(registry: &mut FormatRegistry) {
    registry.register_many(NSF_FORMATS);
}
