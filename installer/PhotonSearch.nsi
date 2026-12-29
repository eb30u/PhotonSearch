Unicode true
RequestExecutionLevel user
ManifestDPIAware true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!define APP "PhotonSearch"
!define VER "1.0.6"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\PhotonSearch"
!define MUI_ICON "..\Mono.ico"
!define MUI_UNICON "..\Mono.ico"
Name "${APP}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\PhotonSearch"
SetCompressor /SOLID lzma
VIProductVersion "1.0.6.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileDescription" "PhotonSearch Setup"
VIAddVersionKey "FileVersion" "${VER}"
VIAddVersionKey "LegalCopyright" "PhotonSearch contributors and Pranshul Soni (MIT)"
!define MUI_WELCOMEPAGE_TEXT "Install PhotonSearch for your Windows account. It will start in the background after setup and each time you sign in.$\r$\n$\r$\nBy default, PhotonSearch indexes file and folder names on all accessible local drives, including removable media. Press Alt + Space to open it. Microsoft Edge WebView2 Runtime is required."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TEXT "PhotonSearch runs in the background. By default, PhotonSearch indexes file and folder names on all accessible local drives, including removable media. Press Alt + Space to open it. If the shortcut is busy, close the other launcher and open PhotonSearch from Start."
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

!macro CheckClosed
check_closed:
  FindWindow $0 "com.protonssearch.island-sic" "com.protonssearch.island-siw"
  StrCmp $0 0 proceed
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Close PhotonSearch first. Press Alt + Space, then Ctrl + Q. Select Retry to continue." /SD IDCANCEL IDRETRY check_closed
  SetErrorLevel 2
  Abort
proceed:
!macroend

Function .onInit
  SetShellVarContext current
  SetRegView 64
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\PhotonSearch"
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "PhotonSearch requires 64-bit Windows." /SD IDOK
    SetErrorLevel 3
    Abort
  ${EndIf}
FunctionEnd

Function un.onInit
  SetShellVarContext current
  SetRegView 64
FunctionEnd

Section "PhotonSearch"
  !insertmacro CheckClosed
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File /oname=PhotonSearch.exe "${PAYLOAD}"
  File "..\LICENSE"
  File "..\THIRD_PARTY_NOTICES.md"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  ClearErrors
  WriteRegStr HKCU "${ARP}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${ARP}" "DisplayVersion" "${VER}"
  WriteRegStr HKCU "${ARP}" "DisplayIcon" "$INSTDIR\PhotonSearch.exe"
  WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ARP}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${ARP}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegStr HKCU "${ARP}" "URLInfoAbout" "https://github.com/eb30u/PhotonSearch"
  WriteRegDWORD HKCU "${ARP}" "NoModify" 1
  WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
  CreateShortcut "$SMPROGRAMS\PhotonSearch.lnk" "$INSTDIR\PhotonSearch.exe"
  WriteRegStr HKCU "${RUNKEY}" "PhotonSearch" '"$INSTDIR\PhotonSearch.exe" --autostart'
  IfErrors failed
  ReadRegStr $1 HKCU "${RUNKEY}" "ProtonSearchIsland"
  ${If} $1 == '"$LOCALAPPDATA\ProtonSearchIsland\ProtonSearchIsland.exe" --autostart'
    DeleteRegValue HKCU "${RUNKEY}" "ProtonSearchIsland"
  ${EndIf}
  ClearErrors
  Exec '"$INSTDIR\PhotonSearch.exe" --autostart'
  IfErrors failed
  Goto done
failed:
  SetErrorLevel 4
  Abort "Could not complete setup. Check your account permissions and retry."
done:
SectionEnd

Section "Uninstall"
  !insertmacro CheckClosed
  ClearErrors
  Delete "$INSTDIR\PhotonSearch.exe"
  IfErrors locked
  ReadRegStr $1 HKCU "${RUNKEY}" "PhotonSearch"
  ${If} $1 == '"$INSTDIR\PhotonSearch.exe" --autostart'
    DeleteRegValue HKCU "${RUNKEY}" "PhotonSearch"
  ${EndIf}
  Delete "$SMPROGRAMS\PhotonSearch.lnk"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  DeleteRegKey HKCU "${ARP}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Goto done
locked:
  SetErrorLevel 5
  Abort "Close PhotonSearch and retry."
done:
SectionEnd
