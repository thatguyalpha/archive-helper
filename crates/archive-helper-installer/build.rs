fn main() {
    let mut res = tauri_winres::WindowsResource::new();
    res.set_icon("../archive-helper-gui/icons/icon.ico");
    res.set("FileDescription", "Archive Helper Setup");
    res.set("ProductName", "Archive Helper");
    res.set("OriginalFilename", "ArchiveHelperSetup.exe");
    res.set("InternalName", "ArchiveHelperSetup");
    res.set_manifest(
        r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>"#,
    );
    if let Err(err) = res.compile() {
        panic!("Failed to compile Windows resources: {err}");
    }
}
