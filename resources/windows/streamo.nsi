; NSIS installer script for Streamo (per-user install, no UAC prompt).
; Invoked by scripts/package-windows.ps1:
;   makensis -DVERSION=0.4.0 -DARCH=x64 -DBIN_PATH=... -DOUT_FILE=... resources\windows\streamo.nsi

Unicode True
!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "0.4.0"
!endif
!ifndef ARCH
  !define ARCH "x64"
!endif
!ifndef BIN_PATH
  !define BIN_PATH "..\..\target\release\streamo.exe"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\..\dist\Streamo-${VERSION}-windows-${ARCH}-setup.exe"
!endif

!define APP_NAME "Streamo"
!define PUBLISHER "midudev"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"

Name "${APP_NAME} ${VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ICON "streamo.ico"
!define MUI_UNICON "streamo.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\streamo.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "..\..\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Spanish"

Section "Streamo (required)" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"

  File "/oname=streamo.exe" "${BIN_PATH}"
  File "..\..\LICENSE"
  File "..\..\NOTICE.md"
  File "..\..\THIRD_PARTY_LICENSES.md"
  File "streamo.ico"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\streamo.exe" "" "$INSTDIR\streamo.ico" 0
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "URLInfoAbout" "https://midu.live"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\streamo.ico"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Desktop Shortcut" SecDesktop
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\streamo.exe" "" "$INSTDIR\streamo.ico" 0
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\streamo.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE.md"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES.md"
  Delete "$INSTDIR\streamo.ico"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"
  Delete "$DESKTOP\${APP_NAME}.lnk"

  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
