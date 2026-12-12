; Per-user Windows installer for rBlink (no administrator rights needed).
; Built by package-all.sh: makensis -DVERSION=<v> -DSTAGE=<dir> -DOUTFILE=<exe> rblink.nsi
; STAGE holds rblink.exe, createImageCache.exe, rclone.exe, rBlink.ico, the
; samples and the documentation.

Unicode true
!include "MUI2.nsh"

!ifndef VERSION
  !error "pass -DVERSION=<version>"
!endif
!ifndef STAGE
  !error "pass -DSTAGE=<staging directory>"
!endif
!ifndef OUTFILE
  !error "pass -DOUTFILE=<installer path>"
!endif

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\rBlink"

Name "rBlink"
OutFile "${OUTFILE}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\rBlink"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
SetCompressor /SOLID lzma
BrandingText "rBlink ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "rBlink"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "rBlink installer"
VIAddVersionKey "CompanyName" "Michael Ring"
VIAddVersionKey "LegalCopyright" "Michael Ring, 0BSD"

!define MUI_ICON "${STAGE}\rBlink.ico"
!define MUI_UNICON "${STAGE}\rBlink.ico"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_NODESC
!define MUI_FINISHPAGE_RUN "$INSTDIR\rblink.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start rBlink"

!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "rBlink" SecMain
  SectionIn RO
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File "${STAGE}\rblink.exe"
  File "${STAGE}\createImageCache.exe"
  File "${STAGE}\rclone.exe"
  File "${STAGE}\rBlink.ico"
  File "${STAGE}\rBlink.json.sample"
  File "${STAGE}\createImageCache.json.sample"
  File "${STAGE}\README.md"
  File "${STAGE}\License.md"
  File "${STAGE}\THIRD-PARTY-NOTICES.txt"
  WriteUninstaller "$INSTDIR\Uninstall rBlink.exe"
  CreateShortCut "$SMPROGRAMS\rBlink.lnk" "$INSTDIR\rblink.exe" "" "$INSTDIR\rBlink.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "rBlink"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Michael Ring"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\rBlink.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall rBlink.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLInfoAbout" "https://github.com/michael-ring/rBlink"
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section /o "Desktop shortcut" SecDesktop
  SetShellVarContext current
  CreateShortCut "$DESKTOP\rBlink.lnk" "$INSTDIR\rblink.exe" "" "$INSTDIR\rBlink.ico"
SectionEnd

; Configuration in %APPDATA%\rBlink and %APPDATA%\createImageCache, status
; files and the preview cache belong to the user and are kept.
Section "Uninstall"
  SetShellVarContext current
  Delete "$SMPROGRAMS\rBlink.lnk"
  Delete "$DESKTOP\rBlink.lnk"
  Delete "$INSTDIR\rblink.exe"
  Delete "$INSTDIR\createImageCache.exe"
  Delete "$INSTDIR\rclone.exe"
  Delete "$INSTDIR\rBlink.ico"
  Delete "$INSTDIR\rBlink.json.sample"
  Delete "$INSTDIR\createImageCache.json.sample"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\License.md"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\Uninstall rBlink.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
