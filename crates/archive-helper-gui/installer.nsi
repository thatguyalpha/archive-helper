!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "0.4.1"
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

Section "Install"
  SetOutPath "$INSTDIR"

  ; Wait briefly if a running ArchiveHelper instance is exiting during an update
  StrCpy $0 0
  retry_delete:
    ClearErrors
    IfFileExists "$INSTDIR\ArchiveHelper.exe" 0 +3
    Delete "$INSTDIR\ArchiveHelper.exe"
    IfErrors 0 done_delete
    IntOp $0 $0 + 1
    IntCmp $0 25 done_delete
    Sleep 200
    Goto retry_delete
  done_delete:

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

  IfSilent 0 +2
    Exec '"$INSTDIR\ArchiveHelper.exe"'
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\ArchiveHelper.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\ArchiveHelper.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper"
  DeleteRegKey HKCU "Software\ArchiveHelper"
SectionEnd
