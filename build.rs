//! Build provenance, because a tail needs a software bill of materials.

fn main() {
    built::write_built_file().expect("failed to acquire build provenance");
}
