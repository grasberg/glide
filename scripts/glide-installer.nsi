; Glide Pure-Rust Windows Per-User Installer (NSIS 3.0+)
; Supports two-pass signed uninstaller generation (-DGENERATE_UNINST / -DSIGNED_UNINST=...).

Unicode true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "2.3.1"
!endif
!ifndef SOURCE_DIR
  !define SOURCE_DIR "..\dist\Glide-${APP_VERSION}-win-x64"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\dist\Glide-${APP_VERSION}-win-x64-Setup.exe"
!endif
!ifndef ICON_FILE
  !define ICON_FILE "..\assets\icon.ico"
!endif

Name "Glide ${APP_VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Glide"
InstallDirRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "InstallLocation"
RequestExecutionLevel user
ShowInstDetails nevershow
ShowUninstDetails nevershow

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "Glide"
VIAddVersionKey "CompanyName" "Neonex AB"
VIAddVersionKey "FileDescription" "Glide ${APP_VERSION} Setup"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright © Neonex AB"

!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\Glide.exe"
!define MUI_FINISHPAGE_RUN_TEXT "$(FINISH_RUN)"

!macro CheckGlideNotRunning
  System::Call 'kernel32::OpenMutexW(i 0x00100000, i 0, w "Local\Glide by Neonex runs") p .r0'
  ${If} $0 != 0
    System::Call 'kernel32::CloseHandle(p r0)'
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(GLIDE_RUNNING)"
    Abort
  ${EndIf}
!macroend

!ifdef GENERATE_UNINST
  ; Pass 1: silent stub that solely writes Uninstall Glide.exe so it can be Authenticode-signed
  SilentInstall silent
  !insertmacro MUI_UNPAGE_CONFIRM
  !insertmacro MUI_UNPAGE_INSTFILES
  !insertmacro MUI_LANGUAGE "English"
  !insertmacro MUI_LANGUAGE "Swedish"
  Section "GenUninst"
    WriteUninstaller "${UNINST_OUT}"
    Quit
  SectionEnd
!else
  !insertmacro MUI_PAGE_WELCOME
  !insertmacro MUI_PAGE_DIRECTORY
  !insertmacro MUI_PAGE_INSTFILES
  !insertmacro MUI_PAGE_FINISH

  !insertmacro MUI_UNPAGE_CONFIRM
  !insertmacro MUI_UNPAGE_INSTFILES

  !insertmacro MUI_LANGUAGE "English"
  !insertmacro MUI_LANGUAGE "Swedish"

  Function .onInit
    !insertmacro CheckGlideNotRunning
  FunctionEnd

  Section "Glide" SecMain
    SetOutPath "$INSTDIR"
    File /r "${SOURCE_DIR}\*.*"

    !ifdef SIGNED_UNINST
      File "/oname=$INSTDIR\Uninstall Glide.exe" "${SIGNED_UNINST}"
    !else
      WriteUninstaller "$INSTDIR\Uninstall Glide.exe"
    !endif

    ; Start Menu shortcuts
    CreateDirectory "$SMPROGRAMS\Glide"
    CreateShortcut "$SMPROGRAMS\Glide\Glide.lnk" "$INSTDIR\Glide.exe" "" "$INSTDIR\Glide.exe" 0
    CreateShortcut "$SMPROGRAMS\Glide\Uninstall Glide.lnk" "$INSTDIR\Uninstall Glide.exe"

    ; Desktop shortcut
    CreateShortcut "$DESKTOP\Glide.lnk" "$INSTDIR\Glide.exe" "" "$INSTDIR\Glide.exe" 0

    ; Add/Remove Programs registration
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    IntFmt $0 "0x%08X" $0

    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "DisplayName" "Glide"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "Publisher" "Neonex AB"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "DisplayIcon" "$INSTDIR\Glide.exe,0"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "UninstallString" '"$INSTDIR\Uninstall Glide.exe"'
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "QuietUninstallString" '"$INSTDIR\Uninstall Glide.exe" /S'
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "NoModify" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "NoRepair" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide" "EstimatedSize" "$0"
  SectionEnd
!endif

LangString FINISH_RUN ${LANG_ENGLISH} "Start Glide now"
LangString FINISH_RUN ${LANG_SWEDISH} "Starta Glide nu"
LangString GLIDE_RUNNING ${LANG_ENGLISH} "Glide is running. Please close Glide first, then try again."
LangString GLIDE_RUNNING ${LANG_SWEDISH} "Glide körs. Stäng Glide först och försök igen."

Function un.onInit
  !insertmacro CheckGlideNotRunning
FunctionEnd

Section "Uninstall"
  ; Remove autostart entry if enabled
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Glide"

  Delete "$DESKTOP\Glide.lnk"
  RMDir /r "$SMPROGRAMS\Glide"

  ; Only what Glide installed. People can choose any folder, also one with
  ; other things in it. `cargo xtask release` stops if a file is missing here.
  ; Without /r, RMDir only removes a folder that is empty.
  Delete "$INSTDIR\Glide.exe"
  Delete "$INSTDIR\glide-uia.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\whisper\.build"
  Delete "$INSTDIR\whisper\LICENSE"
  Delete "$INSTDIR\whisper\ggml-base-q5_1.bin"
  Delete "$INSTDIR\whisper\whisper-server.exe"
  Delete "$INSTDIR\whisper\whisper-server-compat.exe"
  RMDir "$INSTDIR\whisper"
  ; Up to 2.0.16
  Delete "$INSTDIR\llama\.build"
  Delete "$INSTDIR\llama\LICENSE"
  Delete "$INSTDIR\llama\llama-server.exe"
  RMDir "$INSTDIR\llama"
  Delete "$INSTDIR\Uninstall Glide.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide"
SectionEnd
