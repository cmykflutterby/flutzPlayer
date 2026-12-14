use flutz_format_nsf::register_nsf_formats;
use flutz_formats::FormatRegistry;
use serde_json::json;

fn main() {
    let mut registry: FormatRegistry = FormatRegistry::new();
    register_nsf_formats(&mut registry);
    for descriptor in registry.descriptors() {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "format": descriptor.id,
                "friendly_name": descriptor.friendly_name,
                "extensions": descriptor.extensions,
                "wrapped_extensions": descriptor.wrapped_extensions,
                "backend": descriptor.backend.as_str(),
                "content_kind": descriptor.content_kind.as_str(),
                "mastering": descriptor.mastering.as_str(),
                "supports_metadata": descriptor.supports_metadata,
                "supports_looping": descriptor.supports_looping,
                "status": "ok",
            }))
            .expect("registry record serializes")
        );
    }
    println!(
        "{}",
        serde_json::to_string(&json!({
            "scenario": "format-registry",
            "format_count": registry.descriptors().len(),
            "status": "ok",
        }))
        .expect("registry summary serializes")
    );
    assert_eq!(registry.descriptors().len(), 3);
    for extension in ["nsf", "nsfe", "fns"] {
        assert!(registry.find_by_extension(extension).is_some());
    }
}
