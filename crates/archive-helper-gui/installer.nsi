!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef SRC_EXE
  !define SRC_EXE "..\..\target\release\ArchiveHelper.exe"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\..\target\release\bundle\nsis\ArchiveHelper_${VERSION}_x64-setup.exe"
!endif
!ifndef ICON_PATH
  !define ICON_PATH "icons\icon.ico"
!endif

Name "ArchiveHelper"
OutFile "${OUT_FILE}"
Unicode True
InstallDir "$LOCALAPPDATA\ArchiveHelper"
InstallDirRegKey HKCU "Software\ArchiveHelper" "InstallDir"
RequestExecutionLevel user

!define MUI_ICON "${ICON_PATH}"
!define MUI_UNICON "${ICON_PATH}"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function WaitAndDeleteOldExe
  StrCpy $0 0
  retry_delete:
    ClearErrors
    IfFileExists "$INSTDIR\ArchiveHelper.exe" 0 done_delete
    Delete "$INSTDIR\ArchiveHelper.exe"
    IfErrors 0 done_delete
    IntOp $0 $0 + 1
    IntCmp $0 25 done_delete
    Sleep 200
    Goto retry_delete
  done_delete:
FunctionEnd

Section "Install"
  SetOutPath "$INSTDIR"

  ; Wait briefly if a running ArchiveHelper instance is exiting during an update
  Call WaitAndDeleteOldExe

  File /oname=ArchiveHelper.exe "${SRC_EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortCut "$SMPROGRAMS\ArchiveHelper.lnk" "$INSTDIR\ArchiveHelper.exe"

  WriteRegStr HKCU "Software\ArchiveHelper" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "DisplayName" "ArchiveHelper"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "Publisher" "archivehelper"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "DisplayIcon" "$INSTDIR\ArchiveHelper.exe"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper" "NoRepair" 1

  ; Register ArchiveHelper ProgIDs, Capabilities, and OpenWithProgids (HKCU, no admin needed)
  !macro REG_EXT EXT LABEL
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}" "" "${LABEL} Archive (ArchiveHelper)"
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}" "FriendlyTypeName" "${LABEL} Archive (ArchiveHelper)"
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}\DefaultIcon" "" '"$INSTDIR\ArchiveHelper.exe",0'
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}\Application" "ApplicationName" "ArchiveHelper"
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}\Application" "ApplicationDescription" "Fast archive extractor and quick-open launcher"
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}\Application" "ApplicationIcon" '"$INSTDIR\ArchiveHelper.exe",0'
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}\shell\open" "FriendlyAppName" "ArchiveHelper"
    WriteRegStr HKCU "Software\Classes\ArchiveHelper.${LABEL}\shell\open\command" "" '"$INSTDIR\ArchiveHelper.exe" "%1"'
    WriteRegStr HKCU "Software\Classes\${EXT}\OpenWithProgids" "ArchiveHelper.${LABEL}" ""
    WriteRegStr HKCU "Software\ArchiveHelper\Capabilities\FileAssociations" "${EXT}" "ArchiveHelper.${LABEL}"
  !macroend

  !insertmacro REG_EXT ".zip" "zip"
  !insertmacro REG_EXT ".rar" "rar"
  !insertmacro REG_EXT ".7z" "7z"
  !insertmacro REG_EXT ".tar" "tar"
  !insertmacro REG_EXT ".gz" "gz"
  !insertmacro REG_EXT ".tgz" "tgz"
  !insertmacro REG_EXT ".bz2" "bz2"
  !insertmacro REG_EXT ".tbz2" "tbz2"
  !insertmacro REG_EXT ".xz" "xz"
  !insertmacro REG_EXT ".txz" "txz"
  !insertmacro REG_EXT ".zst" "zst"
  !insertmacro REG_EXT ".tzst" "tzst"
  !insertmacro REG_EXT ".osz" "osz"
  !insertmacro REG_EXT ".osk" "osk"
  !insertmacro REG_EXT ".qp" "qp"
  !insertmacro REG_EXT ".qs" "qs"

  WriteRegStr HKCU "Software\ArchiveHelper\Capabilities" "ApplicationName" "ArchiveHelper"
  WriteRegStr HKCU "Software\ArchiveHelper\Capabilities" "ApplicationDescription" "Fast archive extractor and quick-open launcher"
  WriteRegStr HKCU "Software\RegisteredApplications" "ArchiveHelper" "Software\ArchiveHelper\Capabilities"

  IfSilent 0 skip_relaunch
    System::Call 'user32::AllowSetForegroundWindow(i -1)'
    Exec '"$INSTDIR\ArchiveHelper.exe" --focus'
  skip_relaunch:
SectionEnd

Section "Uninstall"
  ; Avoid wiping HKCU registration if a separate portable copy currently owns it.
  ReadRegStr $1 HKCU "Software\Classes\ArchiveHelper.zip\shell\open\command" ""
  StrCmp $1 "" unreg_ah
  StrCmp $1 '"$INSTDIR\ArchiveHelper.exe" "%1"' unreg_ah skip_unreg_ah

  unreg_ah:
  !macro UNREG_EXT EXT LABEL
    DeleteRegKey HKCU "Software\Classes\ArchiveHelper.${LABEL}"
    DeleteRegValue HKCU "Software\Classes\${EXT}\OpenWithProgids" "ArchiveHelper.${LABEL}"
    ReadRegStr $0 HKCU "Software\Classes\${EXT}" ""
    StrCmp $0 "ArchiveHelper.${LABEL}" 0 +2
      DeleteRegValue HKCU "Software\Classes\${EXT}" ""
  !macroend

  !insertmacro UNREG_EXT ".zip" "zip"
  !insertmacro UNREG_EXT ".rar" "rar"
  !insertmacro UNREG_EXT ".7z" "7z"
  !insertmacro UNREG_EXT ".tar" "tar"
  !insertmacro UNREG_EXT ".gz" "gz"
  !insertmacro UNREG_EXT ".tgz" "tgz"
  !insertmacro UNREG_EXT ".bz2" "bz2"
  !insertmacro UNREG_EXT ".tbz2" "tbz2"
  !insertmacro UNREG_EXT ".xz" "xz"
  !insertmacro UNREG_EXT ".txz" "txz"
  !insertmacro UNREG_EXT ".zst" "zst"
  !insertmacro UNREG_EXT ".tzst" "tzst"
  !insertmacro UNREG_EXT ".osz" "osz"
  !insertmacro UNREG_EXT ".osk" "osk"
  !insertmacro UNREG_EXT ".qp" "qp"
  !insertmacro UNREG_EXT ".qs" "qs"

  DeleteRegValue HKCU "Software\RegisteredApplications" "ArchiveHelper"
  DeleteRegKey HKCU "Software\ArchiveHelper\Capabilities"
  skip_unreg_ah:

  Delete "$INSTDIR\ArchiveHelper.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\ArchiveHelper.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper"
  DeleteRegKey HKCU "Software\ArchiveHelper"
SectionEnd
