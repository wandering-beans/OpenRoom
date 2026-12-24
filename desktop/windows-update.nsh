; /UPDATE skips the old uninstaller. Remove only the retired runtime files.
!macro NSIS_HOOK_POSTINSTALL
  ${If} $OldMainBinaryName == "advanced-explorer-desktop.exe"
  ${OrIf} $OldMainBinaryName == "openroom-desktop.exe"
    ${If} ${FileExists} "$INSTDIR\ai-denoise\*.*"
    ${AndIf} ${FileExists} "$INSTDIR\msvcp140.dll"
    ${AndIf} ${FileExists} "$INSTDIR\msvcp140_1.dll"
    ${AndIf} ${FileExists} "$INSTDIR\vcruntime140.dll"
    ${AndIf} ${FileExists} "$INSTDIR\vcruntime140_1.dll"
      ; Never follow a directory junction or symlink outside the installation.
      Push $0
      System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\ai-denoise") i .r0'
      IntOp $0 $0 & 0x400
      ${If} $0 = 0
        Delete "$INSTDIR\ai-denoise\model_bayer.onnx"
        Delete "$INSTDIR\ai-denoise\onnxruntime.dll"
        Delete "$INSTDIR\ai-denoise\DirectML.dll"
        Delete "$INSTDIR\ai-denoise\msvcp140.dll"
        Delete "$INSTDIR\ai-denoise\msvcp140_1.dll"
        Delete "$INSTDIR\ai-denoise\vcruntime140.dll"
        Delete "$INSTDIR\ai-denoise\vcruntime140_1.dll"
        RMDir "$INSTDIR\ai-denoise"
      ${EndIf}
      Pop $0
    ${EndIf}
  ${EndIf}
!macroend
