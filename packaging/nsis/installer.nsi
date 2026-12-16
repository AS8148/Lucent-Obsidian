; Lucent Obsidian: per-user NSIS installer (no admin, no WebView2: the app is one native exe).
; Built by scripts/build-release.ps1, which passes /DVERSION=<x.y.z> /DEXE=<lucent-obsidian.exe> /DOUTFILE=<setup.exe>.
;
; Switches:  /S         silent (the in-app updater runs « /S /RELAUNCH »)
;            /RELAUNCH  start Lucent Obsidian once installed
;            /UPDATE    what Lucent 2.x's own updater passes (« /P /R /UPDATE /ARGS »): same as /S /RELAUNCH
;            /WIPEDATA  (uninstaller only) also delete %APPDATA%\lucent, unless the Tauri Lucent is installed: it
;                       shares that folder.
;
; Upgrade and uninstall close a running copy with « lucent-obsidian.exe --quit »: WM_CLOSE to its sentinel, which
; restores the Windows taskbar first, then waits for it, its guardian and its Win key helper to end.
;
; Lucent Obsidian replaces Lucent 2.x (and WinGloss / WinGlass, its former names): once the new exe is in place the old
; app is uninstalled. Its %APPDATA% folder stays, and the first start copies the settings from it.

!ifndef VERSION
  !error "pass /DVERSION=x.y.z"
!endif
!ifndef EXE
  !error "pass /DEXE=<path to lucent-obsidian.exe>"
!endif
!ifndef OUTFILE
  !define OUTFILE "LucentObsidian_${VERSION}_x64-setup.exe"
!endif

!define NAME "Lucent Obsidian"
!define BIN "lucent-obsidian.exe"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\LucentObsidian"
!define ICON "${__FILEDIR__}\..\..\crates\lucent-app\resources\lucent-obsidian.ico"

Unicode true
ManifestDPIAware true
ManifestSupportedOS all
RequestExecutionLevel user
SetCompressor /SOLID lzma
Name "${NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${NAME}"
InstallDirRegKey HKCU "${UNINSTKEY}" "InstallLocation"
BrandingText "${NAME} ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "FileDescription" "${NAME} installer"
VIAddVersionKey "CompanyName" "Ayoub-Yone"
VIAddVersionKey "LegalCopyright" "MIT"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "x64.nsh"
!include "WinVer.nsh"
!include "WordFunc.nsh"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${BIN}"

Var Relaunch
Var DesktopLnk

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "French"
!insertmacro MUI_LANGUAGE "Spanish"
!insertmacro MUI_LANGUAGE "German"
!insertmacro MUI_LANGUAGE "Turkish"
!insertmacro MUI_LANGUAGE "Arabic"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "PortugueseBR"
!insertmacro MUI_LANGUAGE "Italian"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "Korean"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "Dutch"
!insertmacro MUI_LANGUAGE "Farsi"
!insertmacro MUI_LANGUAGE "Polish"
!insertmacro MUI_LANGUAGE "Hebrew"

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_ICONSTOP "${NAME} needs 64-bit Windows 10 or later." /SD IDOK
    Abort
  ${EndIf}
  ; The pages follow Windows' display language (one of the 16 above, else English): no language prompt.
  SetRegView 64
  StrCpy $Relaunch 0
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/RELAUNCH" $1
  ${IfNot} ${Errors}
    StrCpy $Relaunch 1
  ${EndIf}
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${IfNot} ${Errors}
    StrCpy $Relaunch 1
    SetSilent silent
  ${EndIf}
FunctionEnd

; Uninstall a per-user Lucent / WinGloss / WinGlass.
!macro RETIRE OLD
  ReadRegStr $R9 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OLD}" "InstallLocation"
  StrCpy $R8 $R9 1
  ${If} $R8 == "$\""
    StrCpy $R9 $R9 -1 1
  ${EndIf}
  ${If} ${FileExists} "$DESKTOP\${OLD}.lnk"
    StrCpy $DesktopLnk 1
  ${EndIf}
  ${If} $R9 != ""
  ${AndIf} $R9 != $INSTDIR
  ${AndIf} ${FileExists} "$R9\uninstall.exe"
    ; _?= makes it run in place, so ExecWait really waits; it then cannot delete itself.
    ExecWait '"$R9\uninstall.exe" /S _?=$R9'
    Delete "$R9\uninstall.exe"
    RMDir "$R9"
  ${EndIf}
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${OLD}"
!macroend

; The same for the .msi edition, installed for the whole PC: Windows asks for admin rights. Refused, it stays installed
; but no longer starts with the session.
Function RetireMsi
  StrCpy $R1 0
  ${Do}
    EnumRegKey $R2 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall" $R1
    ${If} $R2 == ""
      ${Break}
    ${EndIf}
    IntOp $R1 $R1 + 1
    ReadRegStr $R3 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R2" "DisplayName"
    ReadRegStr $R4 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$R2" "URLInfoAbout"
    StrCpy $R5 $R2 1
    ${If} $R5 == "{"
    ${AndIf} $R4 != ""
      ; The name alone could be somebody else's « Lucent »: the product page must be ours too.
      ${WordFind} "$R4" "github.com/Ayoub-Yone/" "E+1{" $R6
      ${IfNot} ${Errors}
        ${If} $R3 == "Lucent"
        ${OrIf} $R3 == "WinGloss"
        ${OrIf} $R3 == "WinGlass"
          ExecWait 'msiexec.exe /x $R2 /passive /norestart'
        ${EndIf}
      ${EndIf}
      ClearErrors
    ${EndIf}
  ${Loop}
FunctionEnd

; Close whatever copy runs from any folder, Lucent 2.x included. The new exe does it (extracted under its own name, which is what --quit
; matches), so this also works when the installed one is missing or broken.
Function CloseRunning
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=${BIN}" "${EXE}"
  nsExec::Exec '"$PLUGINSDIR\${BIN}" --quit'
  Pop $0
  Delete "$PLUGINSDIR\${BIN}"
FunctionEnd

Section "Install"
  Call CloseRunning
  SetOutPath "$INSTDIR"
  ; The exe can stay locked a moment after its process ended (antivirus scan): retry for 5 s before asking.
  StrCpy $1 0
  retry:
    ClearErrors
    SetOverwrite try
    File "${EXE}"
    ${If} ${Errors}
    ${AndIf} $1 < 10
      IntOp $1 $1 + 1
      Sleep 500
      Goto retry
    ${EndIf}
  SetOverwrite on
  ${If} ${Errors}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$INSTDIR\${BIN} is in use. Close ${NAME} and retry." /SD IDCANCEL IDRETRY retry
    Abort
  ${EndIf}

  StrCpy $DesktopLnk 0
  !insertmacro RETIRE "Lucent"
  !insertmacro RETIRE "WinGloss"
  !insertmacro RETIRE "WinGlass"
  Call RetireMsi

  WriteUninstaller "$INSTDIR\uninstall.exe"
  ; Lucent replaces the taskbar by default: the shortcut starts it with --hide-taskbar (taken only once the dock is
  ; up, given back on every exit; Settings > Taskbar « Keep » leaves Windows' taskbar alone).
  CreateShortcut "$SMPROGRAMS\${NAME}.lnk" "$INSTDIR\${BIN}" "--hide-taskbar"
  ${If} $DesktopLnk = 1
    CreateShortcut "$DESKTOP\${NAME}.lnk" "$INSTDIR\${BIN}" "--hide-taskbar"
  ${EndIf}

  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "Ayoub-Yone"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${BIN}$\""
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" $0

  ${If} $Relaunch = 1
    Exec '"$INSTDIR\${BIN}" --hide-taskbar'
  ${EndIf}
SectionEnd

Function un.onInit
  SetRegView 64
FunctionEnd

Section "Uninstall"
  ${If} ${FileExists} "$INSTDIR\${BIN}"
    nsExec::Exec '"$INSTDIR\${BIN}" --quit'
    Pop $0
  ${EndIf}
  ; The administrator key helper (Settings > General), if it was turned on: Windows asks for admin rights. Never asked in a
  ; silent run.
  ${IfNot} ${Silent}
  ${AndIf} ${FileExists} "$PROGRAMFILES64\Lucent Obsidian Keys\*.*"
    ExecShellWait "runas" "$INSTDIR\${BIN}" "--lucent-admin-keys off"
  ${EndIf}
  Delete "$INSTDIR\${BIN}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${NAME}.lnk"
  Delete "$DESKTOP\${NAME}.lnk"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "LucentObsidian"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "LucentOptimized"
  DeleteRegKey HKCU "${UNINSTKEY}"
  ; The name Windows shows on the app's notifications (notify.rs).
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\com.ayoubyone.lucent-obsidian"
  ; The graphics card asked for this exe (dxgi_capture.rs).
  DeleteRegValue HKCU "Software\Microsoft\DirectX\UserGpuPreferences" "$INSTDIR\${BIN}"

  ; Settings, widgets and the taskbar state stay unless asked: an uninstall is not a reset. The shared « lucent » folder is the Tauri
  ; Lucent's too, so it is kept while that one is installed.
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/WIPEDATA" $1
  ${IfNot} ${Errors}
    RMDir /r "$APPDATA\lucent-obsidian"
    ReadRegStr $2 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lucent" "InstallLocation"
    ${If} $2 == ""
      RMDir /r "$APPDATA\lucent"
    ${EndIf}
  ${EndIf}
SectionEnd
