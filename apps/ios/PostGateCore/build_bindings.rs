use std::process::Command;

fn main() {
    // Generate Swift bindings
    uniffi::generate_scaffolding("src/lib.udl").unwrap();
}
