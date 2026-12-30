; Lets the setup replace a program that something else has open.
;
; Tauri's check (`CheckIfAppIsRunning`, tauri-apps/tauri#16809) takes everything that has the
; program open for NoteDeck itself, also an antivirus service that only reads it, and gives up with
; "Insufficient permissions to close NoteDeck". So before that check: wait for NoteDeck to end, then
; move its program aside. The check then finds nothing at the old place. If NoteDeck still runs
; (as administrator, say), nothing is moved and Tauri's check asks or explains, as before.
!define ND_REPLACE_DIR "${__FILEDIR__}"
!define ND_ASIDE "$INSTDIR\${MAINBINARYNAME}.exe.old"

; 1 while the old program is set aside and the new one is not completely there.
Var NdAside

; $0 = 1 if no process runs the program: Windows does not open a running one for writing.
!macro ND_CAN_REPLACE
  ; GENERIC_WRITE, sharing everything, OPEN_EXISTING
  System::Call 'kernel32::CreateFileW(w "$INSTDIR\${MAINBINARYNAME}.exe", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p .r0'
  ${If} $0 = -1
    StrCpy $0 0
  ${Else}
    System::Call 'kernel32::CloseHandle(p r0)'
    StrCpy $0 1
  ${EndIf}
!macroend

; Looks four times a second. $0 as above.
!macro ND_WAIT ND_LOOKS
  ${For} $1 1 ${ND_LOOKS}
    !insertmacro ND_CAN_REPLACE
    ${If} $0 = 1
      ${ExitFor}
    ${EndIf}
    Sleep 250
  ${Next}
!macroend

!macro ND_SET_ASIDE
  Push $0
  Push $1
  StrCpy $NdAside 0
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ${If} $UpdateMode = 1
      ; NoteDeck started this setup and is ending.
      !insertmacro ND_WAIT 12
      ${If} $0 <> 1
        ; What is left are its helpers, such as `--mcp` for an AI app.
        InitPluginsDir
        File "/oname=$PLUGINSDIR\nd-stop.ps1" "${ND_REPLACE_DIR}\stop.ps1"
        nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\nd-stop.ps1" "$INSTDIR\${MAINBINARYNAME}.exe"'
        Pop $0
        !insertmacro ND_WAIT 28
      ${EndIf}
    ${Else}
      !insertmacro ND_CAN_REPLACE
    ${EndIf}
    ${If} $0 = 1
      Delete "${ND_ASIDE}"
      ClearErrors
      Rename "$INSTDIR\${MAINBINARYNAME}.exe" "${ND_ASIDE}"
      ${IfNot} ${Errors}
        StrCpy $NdAside 1
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ClearErrors
  Pop $1
  Pop $0
!macroend

; The new program is there. An old one that is still open goes at the next update.
!macro ND_DROP_ASIDE
  StrCpy $NdAside 0
  Delete "${ND_ASIDE}"
  ClearErrors
!macroend

; The setup failed or was cancelled: put the old program back, and after "Relaunch" open it again,
; or the user is left without NoteDeck. A macro, because this file is read before the setup
; defines the program's name.
!macro ND_ON_FAILED
Function .onInstFailed
  ${If} $NdAside = 1
    Delete "$INSTDIR\${MAINBINARYNAME}.exe"
    Rename "${ND_ASIDE}" "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $NdAside 0
  ${EndIf}
  ${If} $UpdateMode = 1
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "/R" $1
    ${IfNot} ${Errors}
    ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ${GetOptions} $0 "/ARGS" $1
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "$1"
    ${EndIf}
  ${EndIf}
FunctionEnd
!macroend
