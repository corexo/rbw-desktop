; makensis /DAppVersion=... /DPayloadDir=... /DOutputFile=... Fastwarden.nsi
Unicode true
!include "MUI2.nsh"
!include "WinVer.nsh"
!include "x64.nsh"

!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\Fastwarden"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"
!define BROWSER "Software\Mozilla\NativeMessagingHosts\fastwarden"
!define CHROME "Software\Google\Chrome\NativeMessagingHosts\fastwarden"
!define EDGE "Software\Microsoft\Edge\NativeMessagingHosts\fastwarden"
!define SHORTCUT "$SMPROGRAMS\Fastwarden.lnk"

Name "Fastwarden ${AppVersion}"
OutFile "${OutputFile}"
InstallDir "$LOCALAPPDATA\Programs\Fastwarden"
InstallDirRegKey HKCU "${ARP}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetDateSave off
ShowInstDetails show
ShowUninstDetails show

!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Use the same explicit manifest for installation and removal. Never recurse
; when deleting: unknown files, including anything the user put here, stay.
!macro payload action
  !insertmacro ${action} "" "Fastwarden.exe"
  !insertmacro ${action} "" "rbw.exe"
  !insertmacro ${action} "" "rbw-agent.exe"
  !insertmacro ${action} "" "LICENSE.txt"
  !insertmacro ${action} "" "rbw-ng-LICENSE.txt"
  !insertmacro ${action} "\browser-extension" "background.js"
  !insertmacro ${action} "\browser-extension" "content.js"
  !insertmacro ${action} "\browser-extension" "icon.png"
  !insertmacro ${action} "\browser-extension" "manifest.json"
  !insertmacro ${action} "\browser-extension" "passkey.html"
  !insertmacro ${action} "\browser-extension" "passkey.js"
  !insertmacro ${action} "\browser-extension" "passkeys-background.js"
  !insertmacro ${action} "\browser-extension" "passkeys-page.js"
  !insertmacro ${action} "\browser-extension" "passkeys.js"
  !insertmacro ${action} "\browser-extension" "popup.html"
  !insertmacro ${action} "\browser-extension" "popup.js"
!macroend

!macro install_file dir file
  SetOutPath "$INSTDIR${dir}"
  File "${PayloadDir}${dir}\${file}"
!macroend

!macro delete_file dir file
  Delete "$INSTDIR${dir}\${file}"
  IfErrors failed
!macroend

Function .onInit
  SetShellVarContext current
  ${IfNot} ${IsNativeAMD64}
  ${OrIfNot} ${AtLeastWin11}
    MessageBox MB_OK|MB_ICONSTOP "Fastwarden requires Windows 11 or later on x64." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  ReadRegStr $0 HKCU "${ARP}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} $0 != $INSTDIR
    MessageBox MB_OK|MB_ICONSTOP "Uninstall Fastwarden before changing its location." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
FunctionEnd

Section "Fastwarden"
  ClearErrors
  !insertmacro payload install_file
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "${SHORTCUT}" "$INSTDIR\Fastwarden.exe"
  WriteRegStr HKCU "${ARP}" "DisplayName" "Fastwarden"
  WriteRegStr HKCU "${ARP}" "DisplayVersion" "${AppVersion}"
  WriteRegStr HKCU "${ARP}" "DisplayIcon" '"$INSTDIR\Fastwarden.exe"'
  WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ARP}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${ARP}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${ARP}" "NoModify" 1
  WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
  IfErrors failed done
  failed:
    SetErrorLevel 1
    Abort "Fastwarden could not be installed. Close the app and its agent, then retry."
  done:
SectionEnd

Function un.onInit
  SetShellVarContext current
  ReadRegStr $0 HKCU "${ARP}" "InstallLocation"
  ${If} $0 == ""
  ${OrIf} $0 != $INSTDIR
    MessageBox MB_OK|MB_ICONSTOP "Uninstall Fastwarden from the Windows account that installed it." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
FunctionEnd

; Leave pointers to other installations and unrelated registry values alone.
!macro unregister_browser location manifest
  ReadRegStr $0 HKCU "${location}" ""
  ${If} $0 == "$INSTDIR\${manifest}"
    ClearErrors
    DeleteRegValue HKCU "${location}" ""
    IfErrors failed
    DeleteRegKey /ifempty HKCU "${location}"
  ${EndIf}
!macroend

Section "Uninstall"
  ; RegGetValueW: restrict to REG_SZ, and do not treat access errors as opt-out.
  ; Fastwarden's own Run command is at most 260 UTF-16 units (plus NUL).
  StrCpy $1 1024
  System::Call 'advapi32::RegGetValueW(p 0x80000001, w "${RUN}", w "Fastwarden", i 0x10000002, p 0, w .r0, *i r1) i.r2'
  ${If} $2 == 2   ; missing
  ${OrIf} $2 == 1630 ; different value type
  ${OrIf} $2 == 234 ; too long to be ours
    Goto delete_files
  ${ElseIf} $2 != 0
    Goto failed
  ${EndIf}
  StrCmp $0 '"$INSTDIR\Fastwarden.exe" --background' 0 delete_files
  ClearErrors
  DeleteRegValue HKCU "${RUN}" "Fastwarden"
  IfErrors failed

  delete_files:
    !insertmacro unregister_browser "${BROWSER}" "fastwarden.json"
    !insertmacro unregister_browser "${CHROME}" "fastwarden-chrome.json"
    !insertmacro unregister_browser "${EDGE}" "fastwarden-edge.json"
    ClearErrors
    !insertmacro payload delete_file
    !insertmacro delete_file "" "fastwarden.json"
    !insertmacro delete_file "" "fastwarden-chrome.json"
    !insertmacro delete_file "" "fastwarden-edge.json"
    RMDir "$INSTDIR\browser-extension"
    ClearErrors
    Delete "${SHORTCUT}"
    IfErrors failed
    Delete "$INSTDIR\Uninstall.exe"
    IfErrors failed
    RMDir "$INSTDIR"
    ClearErrors
    DeleteRegKey HKCU "${ARP}"
    Goto done
  failed:
    SetErrorLevel 1
    Abort "Fastwarden could not be removed. Close the app and its agent, then retry."
  done:
SectionEnd
