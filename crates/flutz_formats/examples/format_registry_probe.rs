use flutz_formats::FormatRegistry;
use serde_json::json;

fn main() {
    let mut registry = FormatRegistry::new();
    flutz_format_midi::register_midi_formats(&mut registry);
    flutz_format_mp3::register_mp3_formats(&mut registry);
    flutz_format_flac::register_flac_formats(&mut registry);
    flutz_format_ogg::register_ogg_formats(&mut registry);
    flutz_format_pcm::register_pcm_formats(&mut registry);
    flutz_format_aac::register_aac_formats(&mut registry);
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
        .expect("summary record serializes")
    );
}
