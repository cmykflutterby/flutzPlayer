use crate::model::{BackendKind, ContentKind, MasteringCapability};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FormatDescriptor {
    pub id: &'static str,
    pub friendly_name: &'static str,
    pub extensions: &'static [&'static str],
    pub wrapped_extensions: &'static [&'static str],
    pub content_kind: ContentKind,
    pub backend: BackendKind,
    pub mastering: MasteringCapability,
    pub supports_metadata: bool,
    pub supports_looping: bool,
}

impl FormatDescriptor {
    pub fn handles_extension(&self, extension: &str) -> bool {
        let extension = extension.trim_start_matches('.');
        self.extensions
            .iter()
            .chain(self.wrapped_extensions.iter())
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
    }
}

#[derive(Debug, Clone, Default)]
pub struct FormatRegistry {
    descriptors: Vec<FormatDescriptor>,
}

impl FormatRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, descriptor: FormatDescriptor) {
        if !self
            .descriptors
            .iter()
            .any(|existing| existing.id == descriptor.id)
        {
            self.descriptors.push(descriptor);
        }
    }

    pub fn register_many(&mut self, descriptors: &[FormatDescriptor]) {
        for descriptor in descriptors {
            self.register(*descriptor);
        }
    }

    pub fn descriptors(&self) -> &[FormatDescriptor] {
        &self.descriptors
    }

    pub fn find_by_extension(&self, extension: &str) -> Option<&FormatDescriptor> {
        self.descriptors
            .iter()
            .find(|descriptor| descriptor.handles_extension(extension))
    }
}
