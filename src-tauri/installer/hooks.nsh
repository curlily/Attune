; What Attune adds to Tauri's installer: uninstalling leaves nothing behind.
;
; The checkbox on the uninstaller's first page keeps the user's data. Tauri
; made it for the opposite ("Delete the application data"); installer/
; English.nsh changes its text, and NSIS_HOOK_PREUNINSTALL turns its answer
; around before Tauri's own code reads it.
;
; An installer can run this uninstaller first ("Uninstall before
; installing"), which is an update to the user: that keeps everything. It
; runs it in place, while an ordinary uninstall runs from a copy in the temp
; folder.

!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode = 1
  ${OrIf} $EXEDIR == $INSTDIR
  ${OrIf} $DeleteAppDataCheckboxState = 1
    StrCpy $DeleteAppDataCheckboxState 0
  ${Else}
    StrCpy $DeleteAppDataCheckboxState 1
    !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
    ; Browser profiles and downloaded updates (core/src/cleanup.rs).
    DetailPrint "Removing settings and sign-ins..."
    nsExec::Exec '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-data'
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
    ; Tauri removed these once already, but WebView2 can hold on to its files
    ; for a moment after Attune closes.
    StrCpy $0 0
    ${While} $0 < 20
      RmDir /r "$APPDATA\${BUNDLEID}"
      RmDir /r "$LOCALAPPDATA\${BUNDLEID}"
      ${IfNot} ${FileExists} "$APPDATA\${BUNDLEID}\*.*"
      ${AndIfNot} ${FileExists} "$LOCALAPPDATA\${BUNDLEID}\*.*"
        ${Break}
      ${EndIf}
      Sleep 500
      IntOp $0 $0 + 1
    ${EndWhile}

    ; The profiles' folder, if Attune was installed somewhere else. Both only
    ; if empty.
    RmDir "$LOCALAPPDATA\${PRODUCTNAME}"
    RmDir "$INSTDIR"

    ; What Windows noted down about Attune.
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${PRODUCTNAME}"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\${BUNDLEID}"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Start\TileProperties\W~${BUNDLEID}"
  ${EndIf}
!macroend
