; Installer hooks (Tauri NSIS).

; Up to 0.2.5 the maker was called ZeroFoundry, and Tauri keeps the install
; folder under Software\<maker>\<product>. Without this, an update would not find
; a copy in a folder the user chose and would put a second one in the default
; folder. It takes the folder over once; the new key then wins.
!define ZC_OLD_KEY "Software\ZeroFoundry"

!macro ZC_TAKE_OVER_FOLDER
  Push $R8
  Push $R9
  ReadRegStr $R8 HKCU "Software\ZeroSmith\ZeroConverter" ""
  ReadRegStr $R9 HKCU "${ZC_OLD_KEY}\ZeroConverter" ""
  ${If} $R8 == ""
  ${AndIf} $R9 != ""
    WriteRegStr HKCU "Software\ZeroSmith\ZeroConverter" "" $R9
    ; Leave a folder given with /D alone.
    ${If} $INSTDIR == "$LOCALAPPDATA\ZeroConverter"
      StrCpy $INSTDIR $R9
    ${EndIf}
  ${EndIf}
  Pop $R9
  Pop $R8
!macroend

; Before the pages: the "already installed" page runs the old uninstaller with
; this folder. A silent install has no pages, so the hook below covers it.
!define MUI_CUSTOMFUNCTION_GUIINIT zcTakeOverFolder
Function zcTakeOverFolder
  !insertmacro ZC_TAKE_OVER_FOLDER
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  !insertmacro ZC_TAKE_OVER_FOLDER
  SetOutPath $INSTDIR
!macroend

; The new key is written by now.
!macro NSIS_HOOK_POSTINSTALL
  DeleteRegKey HKCU "${ZC_OLD_KEY}\ZeroConverter"
  DeleteRegKey /ifempty HKCU "${ZC_OLD_KEY}"
!macroend

; Before the files go: take "Convert with ZeroConverter" out of the
; right-click menu (per-user registry keys the app wrote).
!macro NSIS_HOOK_PREUNINSTALL
  ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --unregister-menu'
!macroend
