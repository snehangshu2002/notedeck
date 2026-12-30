; The first page when NoteDeck is already installed: update (or repair), or uninstall.
;
; Tauri's own page advises to uninstall the old version first and never says "update". Its template
; has no hook to change that, so this page comes before it. "Update" then sends the setup past the
; pages with nothing to decide, by the flags for a setup without questions (`$PassiveMode` and
; `$UpdateMode`), and `ND_BEGIN` takes them back before anything is installed, so that a running
; NoteDeck is still asked about and the last page is shown.
;
; An installation of the .msi is left to Tauri's page, which has to remove it.
Page custom NdExisting NdExistingLeave

; Runs before all other sections, because it is the first.
Section "-NdBegin"
  Call NdBegin
SectionEnd

Var NdSkipping ; 1 while the flags are only set to pass the pages
Var NdUninstall ; the choice: 1 is uninstall
Var NdInstalled ; the installed version
Var NdFolder
Var NdText
Var NdVerb
Var NdFirst
Var NdSecond

; A macro, because this file is read before the setup declares its variables and defines.
!macro ND_EXISTING_PAGE
Function NdBegin
  ${If} $NdSkipping = 1
    StrCpy $NdSkipping 0
    StrCpy $PassiveMode 0
    StrCpy $UpdateMode 0
  ${EndIf}
FunctionEnd

Function NdExisting
  ; An update from the app, or a setup without questions.
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    Abort
  ${EndIf}
  ReadRegStr $NdInstalled SHCTX "${UNINSTKEY}" "DisplayVersion"
  ReadRegStr $0 SHCTX "${UNINSTKEY}" "UninstallString"
  Call FindWixInstall
  Call GetPreviousInstallLocation
  StrCpy $NdFolder $PreviousInstallDir
  ${If} $0 == ""
  ${OrIf} $NdInstalled == ""
  ${OrIf} $WixSearchResult != ""
  ${OrIf} $NdFolder == ""
  ${OrIfNot} ${FileExists} "$NdFolder\${MAINBINARYNAME}.exe"
    Abort
  ${EndIf}

  nsis_tauri_utils::SemverCompare "${VERSION}" $NdInstalled
  Pop $0
  ${If} $0 = 1
    StrCpy $NdVerb "&Update"
    StrCpy $1 "Update ${PRODUCTNAME} from $NdInstalled to ${VERSION} (recommended)"
    StrCpy $NdText "${PRODUCTNAME} $NdInstalled is installed on this computer. This setup updates it to ${VERSION}."
    !insertmacro MUI_HEADER_TEXT "Update ${PRODUCTNAME}" "Version $NdInstalled is already installed."
  ${ElseIf} $0 = 0
    StrCpy $NdVerb "&Repair"
    StrCpy $1 "Repair ${PRODUCTNAME} ${VERSION}: install its program files again"
    StrCpy $NdText "${PRODUCTNAME} ${VERSION} is already installed on this computer."
    !insertmacro MUI_HEADER_TEXT "Repair or uninstall ${PRODUCTNAME}" "This version is already installed."
  ${Else}
    StrCpy $NdVerb "&Replace"
    StrCpy $1 "Replace $NdInstalled with the older version ${VERSION} (not recommended)"
    StrCpy $NdText "A newer version, ${PRODUCTNAME} $NdInstalled, is installed on this computer. To keep it, click Cancel."
    !insertmacro MUI_HEADER_TEXT "A newer ${PRODUCTNAME} is installed" "This setup has the older version ${VERSION}."
  ${EndIf}

  nsDialogs::Create 1018
  Pop $0
  ${NSD_CreateLabel} 0 0 100% 24u $NdText
  Pop $0
  ${NSD_CreateRadioButton} 10u 32u -10u 10u $1
  Pop $NdFirst
  ${NSD_OnClick} $NdFirst NdChoice
  ${NSD_CreateLabel} 22u 44u -22u 20u "Only the program is replaced. Your notes, PDF highlights, tags and settings stay as they are."
  Pop $0
  ${NSD_CreateRadioButton} 10u 72u -10u 10u "Uninstall ${PRODUCTNAME}"
  Pop $NdSecond
  ${NSD_OnClick} $NdSecond NdChoice
  ${NSD_CreateLabel} 22u 84u -22u 20u "Removes the program. Your libraries stay, with the highlights and tags in them."
  Pop $0
  ${If} $NdUninstall = 1
    ${NSD_Check} $NdSecond
    ${NSD_SetFocus} $NdSecond
  ${Else}
    ${NSD_Check} $NdFirst
    ${NSD_SetFocus} $NdFirst
  ${EndIf}
  Push ""
  Call NdChoice
  nsDialogs::Show
FunctionEnd

; The button says what it does.
Function NdChoice
  Pop $0
  ${NSD_GetState} $NdSecond $0
  GetDlgItem $1 $HWNDPARENT 1
  ${If} $0 = ${BST_CHECKED}
    StrCpy $NdUninstall 1
    SendMessage $1 ${WM_SETTEXT} 0 "STR:&Uninstall"
  ${Else}
    StrCpy $NdUninstall 0
    SendMessage $1 ${WM_SETTEXT} 0 "STR:$NdVerb"
  ${EndIf}
FunctionEnd

Function NdExistingLeave
  ${If} $NdUninstall <> 1
    ; Where it is, not where `/D=` or a default would put it.
    StrCpy $INSTDIR $NdFolder
    StrCpy $NdSkipping 1
    StrCpy $PassiveMode 1
    StrCpy $UpdateMode 1
    Return
  ${EndIf}
  ReadRegStr $0 SHCTX "${UNINSTKEY}" "UninstallString"
  HideWindow
  ClearErrors
  ; In place (`_?=`), so that this waits for it. It asks for itself.
  ExecWait '$0 _?=$NdFolder' $1
  ${If} ${Errors}
    StrCpy $1 2
  ${EndIf}
  ${If} $1 = 0
  ${AndIfNot} ${FileExists} "$NdFolder\${MAINBINARYNAME}.exe"
    ; In place it can't remove itself.
    Delete "$NdFolder\uninstall.exe"
    RMDir "$NdFolder"
    Quit
  ${EndIf}
  ShowWindow $HWNDPARENT ${SW_SHOW}
  BringToFront
  ${If} $1 <> 1 ; 1: cancelled there
    MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
  ${EndIf}
  Abort
FunctionEnd
!macroend
