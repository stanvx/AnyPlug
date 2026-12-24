; AnyPlug Windows Installer — NSIS script
; Installs the AnyPlug program. Using remote devices also needs the usbip-win2
; driver, which has its own installer and license and is not included here; the
; last page links to it.
; ----------------------------------------------------------------------------

!define PRODUCT_NAME "AnyPlug"
!define PRODUCT_VERSION "0.5.0"
!define PRODUCT_PUBLISHER "AnyPlug Contributors"
!define PRODUCT_WEB_SITE "https://github.com/stanvx/AnyPlug"

; Both can be set on the makensis command line with -DNAME=value. Relative paths
; start at this file.
!ifndef EXE_DIR
  !define EXE_DIR "..\..\target\x86_64-pc-windows-gnu\release"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "AnyPlug-${PRODUCT_VERSION}-setup.exe"
!endif

SetCompressor lzma

; Modern UI
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"

; ----------------------------------------
; Installer attributes
; ----------------------------------------
Name "${PRODUCT_NAME} ${PRODUCT_VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$PROGRAMFILES64\${PRODUCT_NAME}"
InstallDirRegKey HKLM "Software\${PRODUCT_NAME}" ""
RequestExecutionLevel admin

; ----------------------------------------
; Version info
; ----------------------------------------
VIProductVersion "${PRODUCT_VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT_NAME}"
VIAddVersionKey "FileVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "ProductVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "FileDescription" "AnyPlug USB/IP Passthrough"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 AnyPlug Contributors"
VIAddVersionKey "CompanyName" "${PRODUCT_PUBLISHER}"

; ----------------------------------------
; Interface settings
; ----------------------------------------
!define MUI_ABORTWARNING
!define MUI_ICON "assets\anyplug.ico"
!define MUI_UNICON "assets\anyplug.ico"

; ----------------------------------------
; Pages
; ----------------------------------------
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "../../LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_LINK "Get the usbip-win2 driver (needed to use remote devices)"
!define MUI_FINISHPAGE_LINK_LOCATION "https://github.com/vadimgrn/usbip-win2/releases"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

; ----------------------------------------
; Languages
; ----------------------------------------
!insertmacro MUI_LANGUAGE "English"

; ----------------------------------------
; Installation sections
; ----------------------------------------
Section "AnyPlug (required)" SecMain
  SectionIn RO

  SetOutPath "$INSTDIR"

  ; Main binary
  ; An update: a running service keeps the file open. Its keys are not touched.
  nsExec::Exec 'sc stop AnyPlug'
  Pop $R0
  ${If} $R0 == 0
    Sleep 5000 ; sessions get a few seconds to end
  ${EndIf}
  File "${EXE_DIR}\anyplug.exe"
  ${If} $R0 == 0
    nsExec::Exec 'sc start AnyPlug'
    Pop $R1
  ${EndIf}

  ; Service helper - install/remove scripts. The service name must match
  ; windows/src/service.rs. Add --allow VID:PID to share only some devices.
  FileOpen $0 "$INSTDIR\install-service.bat" w
  FileWrite $0 '@echo off$\r$\n'
  FileWrite $0 'net session >nul 2>&1 || (echo Right-click this and choose "Run as administrator". & pause & exit /b 1)$\r$\n'
  FileWrite $0 'sc create AnyPlug binPath= "\"$INSTDIR\anyplug.exe\" serve --service" start= auto$\r$\n'
  FileWrite $0 'sc description AnyPlug "Shares USB devices that use the WinUSB driver"$\r$\n'
  FileWrite $0 'netsh advfirewall firewall add rule name="AnyPlug" dir=in action=allow protocol=TCP localport=3240 profile=private program="$INSTDIR\anyplug.exe"$\r$\n'
  FileWrite $0 'sc start AnyPlug$\r$\n'
  FileWrite $0 'echo Only paired computers can use the devices. Pairing the first one now:$\r$\n'
  FileWrite $0 '"$INSTDIR\anyplug.exe" pair --service$\r$\n'
  FileWrite $0 'pause$\r$\n'
  FileClose $0

  FileOpen $1 "$INSTDIR\remove-service.bat" w
  FileWrite $1 '@echo off$\r$\n'
  FileWrite $1 'net session >nul 2>&1 || (echo Right-click this and choose "Run as administrator". & pause & exit /b 1)$\r$\n'
  FileWrite $1 'sc stop AnyPlug$\r$\n'
  FileWrite $1 'sc delete AnyPlug$\r$\n'
  FileWrite $1 'netsh advfirewall firewall delete rule name="AnyPlug"$\r$\n'
  FileWrite $1 'pause$\r$\n'
  FileClose $1

  ; Write uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Start menu shortcuts
  CreateDirectory "$SMPROGRAMS\AnyPlug"
  CreateShortCut "$SMPROGRAMS\AnyPlug\AnyPlug.lnk" "$INSTDIR\anyplug.exe" "" "$INSTDIR\anyplug.exe" 0
  CreateShortCut "$SMPROGRAMS\AnyPlug\Uninstall.lnk" "$INSTDIR\uninstall.exe"
  CreateShortCut "$SMPROGRAMS\AnyPlug\Install Service.lnk" "$INSTDIR\install-service.bat"
  CreateShortCut "$SMPROGRAMS\AnyPlug\Remove Service.lnk" "$INSTDIR\remove-service.bat"

  ; Registry for Add/Remove Programs
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}" \
                   "DisplayName" "${PRODUCT_NAME}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}" \
                   "UninstallString" "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}" \
                   "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}" \
                   "Publisher" "${PRODUCT_PUBLISHER}"
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}" \
                     "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}" \
                     "NoRepair" 1
SectionEnd

; ----------------------------------------
; Uninstaller
; ----------------------------------------
Section "Uninstall"
  ; Stop and remove service
  ExecWait 'sc stop AnyPlug'
  ; Sessions get a few seconds to end
  Sleep 5000
  ExecWait 'sc delete AnyPlug'
  ExecWait 'netsh advfirewall firewall delete rule name="AnyPlug"'

  ; Remove files
  Delete "$INSTDIR\anyplug.exe"
  Delete "$INSTDIR\install-service.bat"
  Delete "$INSTDIR\remove-service.bat"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; Remove shortcuts
  Delete "$SMPROGRAMS\AnyPlug\AnyPlug.lnk"
  Delete "$SMPROGRAMS\AnyPlug\Uninstall.lnk"
  Delete "$SMPROGRAMS\AnyPlug\Install Service.lnk"
  Delete "$SMPROGRAMS\AnyPlug\Remove Service.lnk"
  RMDir "$SMPROGRAMS\AnyPlug"

  ; Remove registry keys
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}"
  DeleteRegKey HKLM "Software\${PRODUCT_NAME}"
SectionEnd
