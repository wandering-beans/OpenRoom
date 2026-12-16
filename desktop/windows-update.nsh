; /UPDATE skips the old uninstaller. Retire only the legacy app's four moved DLLs.
!macro NSIS_HOOK_POSTINSTALL
  ${If} $OldMainBinaryName == "advanced-explorer-desktop.exe"
  ${AndIf} ${FileExists} "$INSTDIR\msvcp140.dll"
  ${AndIf} ${FileExists} "$INSTDIR\msvcp140_1.dll"
  ${AndIf} ${FileExists} "$INSTDIR\vcruntime140.dll"
  ${AndIf} ${FileExists} "$INSTDIR\vcruntime140_1.dll"
    ; Never follow a directory junction or symlink outside the installation.
    Push $0
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\ai-denoise") i .r0'
    IntOp $0 $0 & 0x400
    ${If} $0 = 0
      Delete "$INSTDIR\ai-denoise\msvcp140.dll"
      Delete "$INSTDIR\ai-denoise\msvcp140_1.dll"
      Delete "$INSTDIR\ai-denoise\vcruntime140.dll"
      Delete "$INSTDIR\ai-denoise\vcruntime140_1.dll"
    ${EndIf}
    Pop $0
  ${EndIf}
!macroend
