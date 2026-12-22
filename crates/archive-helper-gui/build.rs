fn main() {
    let mut res = tauri_winres::WindowsResource::new();
    res.set_icon("icons/icon.ico");
    res.set("FileDescription", "ArchiveHelper");
    res.set("ProductName", "ArchiveHelper");
    res.set("OriginalFilename", "ArchiveHelper.exe");
    res.set("InternalName", "ArchiveHelper");
    res.set_manifest(
        r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#,
    );
    if let Err(err) = res.compile() {
        panic!("Failed to compile Windows resources: {err}");
    }
}
