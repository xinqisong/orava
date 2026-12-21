!macro NSIS_HOOK_PREUNINSTALL
  ; 升级向导用 _?=$PreviousInstallDir 原地运行旧卸载器（非静默），可能没有 /UPDATE。
  ; 独立卸载（含 /S 及 /S _?=... 同步静默卸载）仍应视为真卸载，须在模板删除 Run 值前区分。
  !if "${BUNDLEID}" == "io.github.xinqisong.orava"
    ${If} $UpdateMode <> 1
    ${AndIfNot} ${Silent}
    ${AndIf} $EXEPATH == "$INSTDIR\uninstall.exe"
      StrCpy $UpdateMode 1
    ${EndIf}
  !endif
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !if "${BUNDLEID}" == "io.github.xinqisong.orava"
    ${If} $UpdateMode <> 1
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Orava"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Orava"
      ClearErrors
    ${EndIf}
  !endif
!macroend
