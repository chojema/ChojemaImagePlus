; Installer hooks for the Windows file associations.
; Tauri's template only sets each extension's default class; Explorer lists an app under
; "Open with" and Default apps only through OpenWithProgids and Applications\<exe>.

!define CHOJEMA_PROGID "ChojemaImagePlus.Image"
!define CHOJEMA_APPKEY "Software\Classes\Applications\${MAINBINARYNAME}.exe"

; Keep in sync with bundle.fileAssociations in tauri.conf.json (checked by a Rust test).
!macro CHOJEMA_EACH_EXT M
  !insertmacro ${M} "jpg"
  !insertmacro ${M} "jpeg"
  !insertmacro ${M} "jpe"
  !insertmacro ${M} "jfif"
  !insertmacro ${M} "png"
  !insertmacro ${M} "apng"
  !insertmacro ${M} "gif"
  !insertmacro ${M} "webp"
  !insertmacro ${M} "bmp"
  !insertmacro ${M} "ico"
  !insertmacro ${M} "avif"
  !insertmacro ${M} "tif"
  !insertmacro ${M} "tiff"
  !insertmacro ${M} "heic"
  !insertmacro ${M} "heif"
!macroend

; $R1 is "1" when the generic "Image" class of 0.20.10 and earlier belonged to this app.
!macro CHOJEMA_REGISTER EXT
  ${If} $R1 == "1"
    ; The template backed up "Image" as the previous class; carry over the older backup instead.
    ReadRegStr $R0 SHCTX "Software\Classes\.${EXT}" "${CHOJEMA_PROGID}_backup"
    ${If} $R0 == "Image"
      ReadRegStr $R0 SHCTX "Software\Classes\.${EXT}" "Image_backup"
      ${If} $R0 == "Image"
        StrCpy $R0 ""
      ${EndIf}
      WriteRegStr SHCTX "Software\Classes\.${EXT}" "${CHOJEMA_PROGID}_backup" "$R0"
    ${EndIf}
    DeleteRegValue SHCTX "Software\Classes\.${EXT}" "Image_backup"
    DeleteRegValue SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "Image"
  ${EndIf}
  WriteRegStr SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "${CHOJEMA_PROGID}" ""
  WriteRegStr SHCTX "${CHOJEMA_APPKEY}\SupportedTypes" ".${EXT}" ""
!macroend

!macro CHOJEMA_UNREGISTER EXT
  DeleteRegValue SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "${CHOJEMA_PROGID}"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  StrCpy $R1 ""
  ReadRegStr $R0 SHCTX "Software\Classes\Image\shell\open\command" ""
  ${If} $R0 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
    StrCpy $R1 "1"
    DeleteRegKey SHCTX "Software\Classes\Image"
  ${EndIf}
  !insertmacro CHOJEMA_EACH_EXT CHOJEMA_REGISTER
  WriteRegStr SHCTX "${CHOJEMA_APPKEY}" "FriendlyAppName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${CHOJEMA_APPKEY}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  WriteRegStr SHCTX "${CHOJEMA_APPKEY}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  ; SHCNE_ASSOCCHANGED, so Explorer picks up the new handlers without a sign-out.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro CHOJEMA_EACH_EXT CHOJEMA_UNREGISTER
  DeleteRegKey SHCTX "${CHOJEMA_APPKEY}"
!macroend
