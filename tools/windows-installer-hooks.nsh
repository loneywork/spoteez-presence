; Хуки NSIS-установщика SpoTEEZ Presence (bundle.windows.nsis.installerHooks).
; Ключ HKCU\...\Run шаблон Tauri удаляет сам; здесь — отметка «Автозагрузки» диспетчера задач.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${PRODUCTNAME}"
  ${EndIf}
!macroend
