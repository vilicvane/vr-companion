fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    let mut res = tauri_winres::WindowsResource::new();
    res.set_icon("assets/app.ico");
    res.set("ProductName", "VR Companion");
    res.set("FileDescription", "VR Companion");
    res.set("CompanyName", "vilicvane");
    res.set("OriginalFilename", "vr-companion.exe");
    res.set("InternalName", "vr-companion");
    res.set("LegalCopyright", "Copyright (c) vilicvane (MIT)");
    res.set_manifest(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="0.1.0.0" processorArchitecture="*" name="vilicvane.VRCompanion" type="win32"/>
  <description>VR Companion</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#,
    );
    res.compile().expect("compile Windows PE resources");
}
