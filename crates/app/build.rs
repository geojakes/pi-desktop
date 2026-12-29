//! Puts the icon and the version into the program on Windows. gpui adds the
//! manifest.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    let numbers = version.split(['-', '+']).next().unwrap().replace('.', ",");
    let icon = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icon.ico");
    println!("cargo:rerun-if-changed={icon}");
    // gpui gives its windows the icon with the number 1.
    let text = format!(
        r#"1 ICON "{}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Pi Desktop"
      VALUE "FileVersion", "{version}"
      VALUE "ProductName", "Pi Desktop"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Open source under the MIT licence"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon.replace('\\', "/")
    );
    let file = std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("app.rc");
    std::fs::write(&file, text).unwrap();
    embed_resource::compile(file, embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
