; The TinyWispr installer, built by package.ps1. Per user, no administrator rights.
; Folder, registry keys, shortcut and Run value are those of 0.1 (made by Tauri), so it upgrades in place.
;   makensis /DVERSION=0.2.0 /DROOT=<repository> /DOUTFILE=<setup.exe> installer.nsi

Unicode true
ManifestDPIAware true
ManifestDPIAwareness PerMonitorV2
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include MUI2.nsh
!include nsDialogs.nsh
!include FileFunc.nsh
!include Win\RestartManager.nsh

!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\TinyWispr"
!define PRODUCTKEY "Software\MeHashOnHold\TinyWispr"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define APPROVEDKEY "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
; The user's settings, history, recordings and languages.
!define DATA "$LOCALAPPDATA\io.github.mehashonhold.tinywispr"
!define MODELS "${ROOT}\app\resources\models"

Name "TinyWispr"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\TinyWispr"
InstallDirRegKey HKCU "${PRODUCTKEY}" ""

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "TinyWispr"
VIAddVersionKey "FileDescription" "TinyWispr"
VIAddVersionKey "CompanyName" "MeHashOnHold"
VIAddVersionKey "LegalCopyright" "GPL-3.0-only"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!define MUI_ICON "${ROOT}\app\icons\icon.ico"
!define MUI_UNICON "${ROOT}\app\icons\icon.ico"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\tinywispr.exe"
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Create a desktop shortcut"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!insertmacro MUI_PAGE_FINISH

UninstPage custom un.DataPage un.DataLeave
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Var DeleteData
Var DeleteDataBox

; Ask a running copy to end as Windows does at shutdown; it is ended if it will not.
!macro CloseApp
  !insertmacro RestartManager_ShutdownFile "$INSTDIR\tinywispr.exe" $0
  ${If} $0 <> 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Quit TinyWispr (right-click its tray icon), then run this again." /SD IDOK
    Abort "TinyWispr is still running."
  ${EndIf}
!macroend

Function DesktopShortcut
  CreateShortcut "$DESKTOP\TinyWispr.lnk" "$INSTDIR\tinywispr.exe"
FunctionEnd

Section "Install"
  ${If} ${FileExists} "$INSTDIR\tinywispr.exe"
    !insertmacro CloseApp
  ${EndIf}

  SetOutPath "$INSTDIR\resources\models"
  File "${MODELS}\en-ru-uk.tzf.gz"
  File "${MODELS}\silero_vad.onnx.gz"
  File "${MODELS}\tinylid.bin.gz"
  File "${MODELS}\tinypar.tpar.gz"
  SetOutPath "$INSTDIR\skill\tinywispr"
  File "${ROOT}\skill\tinywispr\SKILL.md"
  SetOutPath "$INSTDIR"
  File "${ROOT}\target\release\tinywispr.exe"
  File "${ROOT}\target\release\tinywispr-cli.exe"
  File /oname=LICENSE.txt "${ROOT}\LICENSE"
  File "${ROOT}\app\THIRD-PARTY.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "${PRODUCTKEY}" "" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "TinyWispr"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" '"$INSTDIR\tinywispr.exe"'
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "MeHashOnHold"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTKEY}" "MainBinaryName" "tinywispr.exe"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" "$0"

  ; An existing one is left as it is, so that it stays pinned.
  ${IfNot} ${FileExists} "$SMPROGRAMS\TinyWispr.lnk"
    CreateShortcut "$SMPROGRAMS\TinyWispr.lnk" "$INSTDIR\tinywispr.exe"
  ${EndIf}

  ; 0.1 drew its windows with WebView2, which kept its files here. Nothing else in the folder is touched.
  RMDir /r "${DATA}\EBWebView"
SectionEnd

Function un.onInit
  StrCpy $DeleteData ${BST_UNCHECKED}
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/DELETEAPPDATA" $1
  ${IfNot} ${Errors}
    StrCpy $DeleteData ${BST_CHECKED}
  ${EndIf}
FunctionEnd

Function un.DataPage
  !insertmacro MUI_HEADER_TEXT "Uninstall TinyWispr" "Remove TinyWispr from this PC."
  nsDialogs::Create 1018
  Pop $0
  ${NSD_CreateLabel} 0 0 100% 24u "TinyWispr will be removed from $INSTDIR."
  Pop $0
  ${NSD_CreateCheckbox} 0 34u 100% 24u "Also delete my settings, history, recordings and downloaded languages"
  Pop $DeleteDataBox
  ${NSD_SetState} $DeleteDataBox $DeleteData
  nsDialogs::Show
FunctionEnd

Function un.DataLeave
  ${NSD_GetState} $DeleteDataBox $DeleteData
FunctionEnd

Section "Uninstall"
  !insertmacro CloseApp

  Delete "$INSTDIR\tinywispr.exe"
  Delete "$INSTDIR\tinywispr-cli.exe"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\THIRD-PARTY.txt"
  Delete "$INSTDIR\resources\models\en-ru-uk.tzf.gz"
  Delete "$INSTDIR\resources\models\silero_vad.onnx.gz"
  Delete "$INSTDIR\resources\models\tinylid.bin.gz"
  Delete "$INSTDIR\resources\models\tinypar.tpar.gz"
  Delete "$INSTDIR\skill\tinywispr\SKILL.md"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR\resources\models"
  RMDir "$INSTDIR\resources"
  RMDir "$INSTDIR\skill\tinywispr"
  RMDir "$INSTDIR\skill"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\TinyWispr.lnk"
  Delete "$DESKTOP\TinyWispr.lnk"
  DeleteRegKey HKCU "${UNINSTKEY}"
  DeleteRegValue HKCU "${RUNKEY}" "TinyWispr"
  DeleteRegValue HKCU "${APPROVEDKEY}" "TinyWispr"

  ${If} $DeleteData == ${BST_CHECKED}
    DeleteRegKey HKCU "${PRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "Software\MeHashOnHold"
    RMDir /r "${DATA}"
    RMDir /r "$APPDATA\io.github.mehashonhold.tinywispr"
  ${EndIf}
SectionEnd
