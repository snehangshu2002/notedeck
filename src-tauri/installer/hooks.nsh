; Included by Tauri's NSIS template before the pages are declared.
; Modern UI puts the header image on the left unless this is defined; the NoteDeck
; header art is made for the top right corner.
!define MUI_HEADERIMAGE_RIGHT

!include "${__FILEDIR__}\replace.nsh"
!include "${__FILEDIR__}\existing.nsh"

; "Open with NoteDeck" for folders and files, and the `notedeck` command. Nothing here makes
; NoteDeck the default program of a file type. The list is the one of tauri.linux.conf.json (a test
; in src/open.rs compares them); its fileAssociations are not used on Windows, because Tauri's
; setup would take the types over.
!define ND_HOOKS_DIR "${__FILEDIR__}"
!define ND_CLASSES "Software\Classes"

!macro ND_EACH_TYPE ND_DO
  !insertmacro ${ND_DO} "md"
  !insertmacro ${ND_DO} "markdown"
  !insertmacro ${ND_DO} "mdown"
  !insertmacro ${ND_DO} "mkd"
  !insertmacro ${ND_DO} "html"
  !insertmacro ${ND_DO} "htm"
  !insertmacro ${ND_DO} "xhtml"
  !insertmacro ${ND_DO} "pdf"
  !insertmacro ${ND_DO} "tex"
  !insertmacro ${ND_DO} "ltx"
  !insertmacro ${ND_DO} "latex"
  !insertmacro ${ND_DO} "ipynb"
  !insertmacro ${ND_DO} "docx"
  !insertmacro ${ND_DO} "xlsx"
  !insertmacro ${ND_DO} "xlsm"
  !insertmacro ${ND_DO} "xls"
  !insertmacro ${ND_DO} "ods"
  !insertmacro ${ND_DO} "csv"
  !insertmacro ${ND_DO} "tsv"
  !insertmacro ${ND_DO} "pptx"
  !insertmacro ${ND_DO} "doc"
  !insertmacro ${ND_DO} "odt"
  !insertmacro ${ND_DO} "rtf"
  !insertmacro ${ND_DO} "ppt"
  !insertmacro ${ND_DO} "odp"
  !insertmacro ${ND_DO} "txt"
  !insertmacro ${ND_DO} "text"
  !insertmacro ${ND_DO} "log"
  !insertmacro ${ND_DO} "json"
  !insertmacro ${ND_DO} "yaml"
  !insertmacro ${ND_DO} "yml"
  !insertmacro ${ND_DO} "toml"
  !insertmacro ${ND_DO} "xml"
  !insertmacro ${ND_DO} "bib"
  !insertmacro ${ND_DO} "png"
  !insertmacro ${ND_DO} "jpg"
  !insertmacro ${ND_DO} "jpeg"
  !insertmacro ${ND_DO} "gif"
  !insertmacro ${ND_DO} "webp"
  !insertmacro ${ND_DO} "svg"
  !insertmacro ${ND_DO} "bmp"
  !insertmacro ${ND_DO} "avif"
!macroend

!macro ND_ADD_TYPE ND_EXT
  ; In the menu of a file (Windows 11: "Show more options").
  WriteRegStr SHCTX "${ND_CLASSES}\SystemFileAssociations\.${ND_EXT}\shell\NoteDeck" "" "Open with NoteDeck"
  WriteRegStr SHCTX "${ND_CLASSES}\SystemFileAssociations\.${ND_EXT}\shell\NoteDeck" "Icon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  WriteRegStr SHCTX "${ND_CLASSES}\SystemFileAssociations\.${ND_EXT}\shell\NoteDeck\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  ; In the list of "Open with".
  WriteRegStr SHCTX "${ND_CLASSES}\.${ND_EXT}\OpenWithProgids" "NoteDeck.File" ""
  WriteRegStr SHCTX "${ND_CLASSES}\Applications\${MAINBINARYNAME}.exe\SupportedTypes" ".${ND_EXT}" ""
!macroend

!macro ND_REMOVE_TYPE ND_EXT
  DeleteRegKey SHCTX "${ND_CLASSES}\SystemFileAssociations\.${ND_EXT}\shell\NoteDeck"
  DeleteRegValue SHCTX "${ND_CLASSES}\.${ND_EXT}\OpenWithProgids" "NoteDeck.File"
!macroend

!macro ND_FOLDER_MENU ND_KEY ND_PATH_ARG
  WriteRegStr SHCTX "${ND_CLASSES}\${ND_KEY}\shell\NoteDeck" "" "Open with NoteDeck"
  WriteRegStr SHCTX "${ND_CLASSES}\${ND_KEY}\shell\NoteDeck" "Icon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  WriteRegStr SHCTX "${ND_CLASSES}\${ND_KEY}\shell\NoteDeck\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"${ND_PATH_ARG}$\""
!macroend

; Add the program's folder to the user's PATH, or take it out. NSIS cuts strings at 1024
; characters, which would destroy a long PATH, so PowerShell does it.
!macro ND_PATH ND_ACTION
  InitPluginsDir
  File "/oname=$PLUGINSDIR\nd-path.ps1" "${ND_HOOKS_DIR}\path.ps1"
  nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\nd-path.ps1" ${ND_ACTION} "$INSTDIR"'
  Pop $0
!macroend

!macro ND_TELL_SHELL
  ; SHCNE_ASSOCCHANGED: Explorer reads the menus again.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

; Between the pages: the first hook outside the sections that knows the setup's defines.
!macro NSIS_HOOK_PREFINISHPAGE
  !insertmacro ND_ON_FAILED
  !insertmacro ND_EXISTING_PAGE
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro ND_SET_ASIDE
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro ND_SET_ASIDE
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro ND_DROP_ASIDE
  !insertmacro ND_FOLDER_MENU "Directory" "%1"
  !insertmacro ND_FOLDER_MENU "Directory\Background" "%V"
  WriteRegStr SHCTX "${ND_CLASSES}\NoteDeck.File" "" "NoteDeck file"
  WriteRegStr SHCTX "${ND_CLASSES}\NoteDeck.File\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  WriteRegStr SHCTX "${ND_CLASSES}\NoteDeck.File\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  WriteRegStr SHCTX "${ND_CLASSES}\Applications\${MAINBINARYNAME}.exe" "FriendlyAppName" "NoteDeck"
  WriteRegStr SHCTX "${ND_CLASSES}\Applications\${MAINBINARYNAME}.exe\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  !insertmacro ND_EACH_TYPE ND_ADD_TYPE
  !insertmacro ND_PATH add
  !insertmacro ND_TELL_SHELL
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro ND_DROP_ASIDE
  RMDir "$INSTDIR" ; not empty before, with the old program in it
  ; An update runs the uninstaller too, and installs everything again.
  ${If} $UpdateMode <> 1
    DeleteRegKey SHCTX "${ND_CLASSES}\Directory\shell\NoteDeck"
    DeleteRegKey SHCTX "${ND_CLASSES}\Directory\Background\shell\NoteDeck"
    DeleteRegKey SHCTX "${ND_CLASSES}\NoteDeck.File"
    DeleteRegKey SHCTX "${ND_CLASSES}\Applications\${MAINBINARYNAME}.exe"
    !insertmacro ND_EACH_TYPE ND_REMOVE_TYPE
    !insertmacro ND_PATH remove
    !insertmacro ND_TELL_SHELL
  ${EndIf}
!macroend
