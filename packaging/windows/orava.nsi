; Orava Windows x64 Per-User NSIS Installer (Pure Rust + GPUI)
; - Compatible with v0.1.5 Tauri NSIS installation layout & silent /S updater contract
; - Never touches %APPDATA%\Orava user data
; - Preserves HKCU\...\Run\Orava across upgrades; cleans Run & StartupApproved\Run on real uninstall

Unicode True

!include "MUI2.nsh"
!include "FileFunc.nsh"

!ifndef VERSION
  !define VERSION "0.1.6"
!endif

!ifndef EXE_PATH
  !define EXE_PATH "..\..\target\x86_64-pc-windows-msvc\release\Orava.exe"
!endif

!ifndef ICON_PATH
  !define ICON_PATH "..\..\crates\orava-gpui\assets\icon.ico"
!endif

!ifndef OUT_FILE
  !define OUT_FILE "Orava_${VERSION}_x64-setup.exe"
!endif

!ifndef DEFAULT_INSTALL_DIR
  !define DEFAULT_INSTALL_DIR "$LOCALAPPDATA\Orava"
!endif

!ifndef UNINSTALL_REG_KEY
  !define UNINSTALL_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Orava"
!endif

!ifndef RUN_REG_KEY
  !define RUN_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!endif

!ifndef APPROVED_REG_KEY
  !define APPROVED_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
!endif

Name "Orava"
OutFile "${OUT_FILE}"
InstallDir "${DEFAULT_INSTALL_DIR}"
InstallDirRegKey HKCU "${UNINSTALL_REG_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUnInstDetails show

!define MUI_ICON "${ICON_PATH}"
!define MUI_UNICON "${ICON_PATH}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\Orava.exe"
!define MUI_FINISHPAGE_RUN_TEXT "$(LAUNCH_ORAVA)"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

LangString LAUNCH_ORAVA ${LANG_SIMPCHINESE} "立即启动 Orava"
LangString LAUNCH_ORAVA ${LANG_ENGLISH} "Launch Orava"

LangString UNINSTALL_LINK ${LANG_SIMPCHINESE} "卸载 Orava"
LangString UNINSTALL_LINK ${LANG_ENGLISH} "Uninstall Orava"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "Orava"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "Orava Setup"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "xinqisong"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "AGPL-3.0-only"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"

Section "Orava" SecMain
  SetShellVarContext current
  SetOutPath "$INSTDIR"

  ; 清理旧版 Tauri v0.1.5 遗留运行库，绝不触碰 %APPDATA%\Orava 用户数据
  Delete "$INSTDIR\WebView2Loader.dll"
!ifndef SKIP_SHORTCUTS
  Delete "$SMPROGRAMS\Orava.lnk"
!endif

  SetOverwrite on
  ClearErrors
  File "/oname=Orava.exe" "${EXE_PATH}"
  IfErrors 0 +2
    Abort "Failed to write Orava.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  IfErrors 0 +2
    Abort "Failed to write uninstall.exe"

!ifndef SKIP_SHORTCUTS
  CreateDirectory "$SMPROGRAMS\Orava"
  CreateShortcut "$SMPROGRAMS\Orava\Orava.lnk" "$INSTDIR\Orava.exe" "" "$INSTDIR\Orava.exe" 0
  CreateShortcut "$SMPROGRAMS\Orava\$(UNINSTALL_LINK).lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\uninstall.exe" 0
  CreateShortcut "$DESKTOP\Orava.lnk" "$INSTDIR\Orava.exe" "" "$INSTDIR\Orava.exe" 0
!endif

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0

  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "DisplayName" "Orava"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "DisplayIcon" "$INSTDIR\Orava.exe,0"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "Publisher" "xinqisong"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "URLInfoAbout" "https://github.com/xinqisong/orava"
  WriteRegDWORD HKCU "${UNINSTALL_REG_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_REG_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINSTALL_REG_KEY}" "EstimatedSize" "$0"

  ; 静默 /S 升级与交互覆盖安装均严禁修改或删除 HKCU\...\Run\Orava，完整保留用户自启偏好。
SectionEnd

Section "Uninstall"
  SetShellVarContext current

  Delete "$INSTDIR\Orava.exe"
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

!ifndef SKIP_SHORTCUTS
  Delete "$SMPROGRAMS\Orava.lnk"
  Delete "$SMPROGRAMS\Orava\Orava.lnk"
  Delete "$SMPROGRAMS\Orava\卸载 Orava.lnk"
  Delete "$SMPROGRAMS\Orava\Uninstall Orava.lnk"
  RMDir "$SMPROGRAMS\Orava"
  Delete "$DESKTOP\Orava.lnk"
!endif

  DeleteRegKey HKCU "${UNINSTALL_REG_KEY}"
  DeleteRegValue HKCU "${RUN_REG_KEY}" "Orava"
  DeleteRegValue HKCU "${APPROVED_REG_KEY}" "Orava"
  ClearErrors
SectionEnd
