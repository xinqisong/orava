!macro NSIS_HOOK_PREUNINSTALL
  ; 升级向导用 _?=$PreviousInstallDir 原地运行旧卸载器，可能没有 /UPDATE。
  ; 独立卸载（含 /S）从临时目录执行。须在模板自行删除 Run 值前识别升级。
  ${If} $EXEPATH == "$INSTDIR\uninstall.exe"
    StrCpy $UpdateMode 1
  ${EndIf}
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
