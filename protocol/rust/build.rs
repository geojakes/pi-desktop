//! Generates Rust types from the protocol's JSON Schema at build time, so a
//! schema change breaks every consumer's build at once.

use std::{env, fs, path::Path};

fn main() {
    let schema_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../schema/session-protocol.schema.json");
    println!("cargo:rerun-if-changed={}", schema_path.display());

    let text = fs::read_to_string(&schema_path).expect("read schema");
    let schema: schemars::schema::RootSchema = serde_json::from_str(&text).expect("parse schema");

    // Pi's own commands and records pass through unchanged, with every field
    // kept, so they use hand-written map types instead of generated structs.
    let mut settings = typify::TypeSpaceSettings::default();
    settings.with_replacement("PiCommand", "crate::pi::PiCommand", std::iter::empty());
    settings.with_replacement("PiRecord", "crate::pi::PiRecord", std::iter::empty());
    let mut space = typify::TypeSpace::new(&settings);
    space.add_root_schema(schema).expect("convert schema");

    let file: syn::File =
        syn::parse2(space.to_stream().expect("generate code")).expect("parse generated code");
    let code = prettyplease::unparse(&file);
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("generated.rs");
    fs::write(out, code).expect("write generated code");
}
