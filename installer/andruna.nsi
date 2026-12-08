; Andruna installer (ADR 0017).
;
; Built by installer/build.ps1, which stages the files and writes a defines
; file passed as /DDEFINES=<path>, with:
;   VERSION        product version, a.b.c or a.b.c-suffix (0.1.0-alpha.1)
;   VERSION_NUMERIC its a.b.c part, for the version resource
;   OUTFILE        path of the installer to write
;   ICON           path of the .ico for installer and uninstaller
;   STAGE_X64      folder with the x64 files (optional)
;   STAGE_ARM64    folder with the ARM64 files (optional)
;   SIGN_CMD       signing command with %1 for the file (optional; unsigned without it)
;   RUNTIME        defined when the stages carry andruna-app.exe and the ART
;                  root (art\); the installer then prepares the runtime
;
; Per-user install into %LOCALAPPDATA%\Programs\Andruna without administrator
; rights (P-1). The installer picks the files that match the PC's processor (P-2),
; registers the Android package file types for the manager's install dialog
; (P-3) and an uninstaller under HKCU (P-4).

Unicode true
ManifestDPIAware true
ManifestSupportedOS Win10
RequestExecutionLevel user
; Only the zlib compression module: it is under the zlib/libpng license (ADR 0017).
SetCompressor /SOLID zlib

!ifdef DEFINES
  !include "${DEFINES}"
!endif

!include MUI2.nsh
!include LogicLib.nsh
!include x64.nsh
!include WinVer.nsh
!include FileFunc.nsh

!ifndef VERSION
  !error "VERSION is not defined; build with installer/build.ps1"
!endif
!ifndef STAGE_X64
  !ifndef STAGE_ARM64
    !error "neither STAGE_X64 nor STAGE_ARM64 is defined; build with installer/build.ps1"
  !endif
!endif

!define PRODUCT "Andruna"
!define MANAGER_EXE "Andruna.Manager.exe"
!define UNINSTALLER "Uninstall Andruna.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Andruna"
; The file type of Android packages (P-3); per user, in HKCU\Software\Classes.
!define PROGID "Andruna.Package"
!define CLASSES "Software\Classes"

!ifdef SIGN_CMD
  !uninstfinalize '${SIGN_CMD}' = 0
  !finalize '${SIGN_CMD}' = 0
!endif

Name "${PRODUCT}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Andruna"
ShowInstDetails nevershow
ShowUninstDetails nevershow
BrandingText " "

!ifndef VERSION_NUMERIC
  !define VERSION_NUMERIC "${VERSION}"
!endif
VIProductVersion "${VERSION_NUMERIC}.0"
VIAddVersionKey /LANG=0 "ProductName" "${PRODUCT}"
VIAddVersionKey /LANG=0 "FileDescription" "${PRODUCT} Setup"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "LegalCopyright" "Andruna contributors"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${MANAGER_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "$(FinishRun)"

!insertmacro MUI_PAGE_WELCOME
; The terms (ADR 0174, ADR 0182): the automatic reports about the
; "installed from Google Play" setting and what microG, on by default,
; sends to Google; shown before anything is installed. The same text
; is in docs/user/<language>/terms.md.
!define MUI_PAGE_HEADER_TEXT "$(TermsTitle)"
!define MUI_PAGE_HEADER_SUBTEXT "$(TermsSubtitle)"
!define MUI_LICENSEPAGE_TEXT_TOP "$(TermsTop)"
!define MUI_LICENSEPAGE_TEXT_BOTTOM "$(TermsBottom)"
!insertmacro MUI_PAGE_LICENSE "$(TermsFile)"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

; The first language is the fallback when Windows uses neither.
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Hebrew"
!include "lang\en-US.nsh"
!include "lang\he-IL.nsh"
LicenseLangString TermsFile ${LANG_ENGLISH} "${__FILEDIR__}\lang\terms-en-US.txt"
; Hebrew as rich text: a plain text file is laid out left to right and left
; aligned in the terms control, and its paragraphs take their direction from
; their first word (Andruna). terms-he-IL.rtf is terms-he-IL.txt with each
; paragraph right to left and right aligned (\rtlpar\qr); a test keeps the two
; texts the same.
LicenseLangString TermsFile ${LANG_HEBREW} "${__FILEDIR__}\lang\terms-he-IL.rtf"

Function .onInit
  ${IfNot} ${AtLeastBuild} 22000
    MessageBox MB_OK|MB_ICONSTOP "$(NeedsWindows11)" /SD IDOK
    Abort
  ${EndIf}

  ${If} ${IsNativeARM64}
    !ifndef STAGE_ARM64
      MessageBox MB_OK|MB_ICONSTOP "$(NoBuildForThisPC)" /SD IDOK
      Abort
    !endif
  ${ElseIf} ${IsNativeAMD64}
    !ifndef STAGE_X64
      MessageBox MB_OK|MB_ICONSTOP "$(NoBuildForThisPC)" /SD IDOK
      Abort
    !endif
  ${Else}
    MessageBox MB_OK|MB_ICONSTOP "$(NoBuildForThisPC)" /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

; Ends Andruna processes of this user that run from the install folder (the
; manager, sysd and the apps it started), so their files can be replaced or
; removed. Processes of other users are not touched.
; The installer is a 32-bit program, so $SYSDIR is SysWOW64 and this
; PowerShell is 32-bit: Get-Process gives it no path for 64-bit processes,
; so the processes are found by their executable path through CIM
; (Win32_Process), which works from either.
!macro StopAndruna
  nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -like \"$INSTDIR\*\" } | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"'
  Pop $0
!macroend

; Registers the package file types: the ProgID opens the manager's install
; dialog; each extension lists it under OpenWithProgids and gets it as its
; default only when no other program is the default.
!macro RegisterType EXT
  WriteRegStr HKCU "${CLASSES}\${EXT}\OpenWithProgids" "${PROGID}" ""
  ReadRegStr $0 HKCU "${CLASSES}\${EXT}" ""
  ${If} $0 == ""
    WriteRegStr HKCU "${CLASSES}\${EXT}" "" "${PROGID}"
  ${EndIf}
  WriteRegStr HKCU "${CLASSES}\Applications\${MANAGER_EXE}\SupportedTypes" "${EXT}" ""
!macroend

!macro UnregisterType EXT
  DeleteRegValue HKCU "${CLASSES}\${EXT}\OpenWithProgids" "${PROGID}"
  DeleteRegKey /ifempty HKCU "${CLASSES}\${EXT}\OpenWithProgids"
  ReadRegStr $0 HKCU "${CLASSES}\${EXT}" ""
  ${If} $0 == "${PROGID}"
    DeleteRegValue HKCU "${CLASSES}\${EXT}" ""
  ${EndIf}
  DeleteRegKey /ifempty HKCU "${CLASSES}\${EXT}"
!macroend

Section "Andruna"
  SetShellVarContext current
  !insertmacro StopAndruna
  ; The ART root is replaced as a whole, so that a boot image written for
  ; the previous runtime never stays next to the new one.
  RMDir /r "$INSTDIR\art"
  ; The system root too, so no library of the previous build stays.
  RMDir /r "$INSTDIR\system"
  SetOutPath "$INSTDIR"

  ; Files of the matching architecture. Slots filled by build.ps1:
  ;   Andruna.Manager.exe and its runtime   (always)
  ;   andruna-sysd.exe, andruna-launch.exe
  ;   andruna-app.exe, art\, angle\, gles\  (RUNTIME: the guest ART root
  ;                                          without boot image, ANGLE, the
  ;                                          guest GLES stubs)
  ;   andruna-elf.exe, system\              (RUNTIME: the system root sysd
  ;                                          starts servicemanager and
  ;                                          andruna_inputd from)
  ${If} ${IsNativeARM64}
    !ifdef STAGE_ARM64
      File /r "${STAGE_ARM64}\*.*"
    !endif
  ${Else}
    !ifdef STAGE_X64
      File /r "${STAGE_X64}\*.*"
    !endif
  ${EndIf}

  ; Run by the uninstaller before it removes this folder.
  File "uninstall-cleanup.ps1"
  WriteUninstaller "$INSTDIR\${UNINSTALLER}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\${MANAGER_EXE}"

  ; .apk, .apks, .xapk and .apkm open the install dialog (P-3).
  WriteRegStr HKCU "${CLASSES}\${PROGID}" "" "$(PackageFileType)"
  WriteRegStr HKCU "${CLASSES}\${PROGID}\DefaultIcon" "" "$INSTDIR\${MANAGER_EXE},0"
  WriteRegStr HKCU "${CLASSES}\${PROGID}\shell\open" "" "$(InstallVerb)"
  WriteRegStr HKCU "${CLASSES}\${PROGID}\shell\open\command" "" '"$INSTDIR\${MANAGER_EXE}" --install "%1"'
  WriteRegStr HKCU "${CLASSES}\Applications\${MANAGER_EXE}" "FriendlyAppName" "${PRODUCT}"
  WriteRegStr HKCU "${CLASSES}\Applications\${MANAGER_EXE}\shell\open\command" "" '"$INSTDIR\${MANAGER_EXE}" --install "%1"'
  !insertmacro RegisterType ".apk"
  !insertmacro RegisterType ".apks"
  !insertmacro RegisterType ".xapk"
  !insertmacro RegisterType ".apkm"
  ; SHCNE_ASSOCCHANGED: Explorer picks up the new file types.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'

  !ifdef RUNTIME
    ; The andrunaRuntime capability on the install folder (ADR 0036) and the
    ; boot image, written on this PC (ADR 0043). If this fails, sysd does it
    ; again in the background when it starts.
    DetailPrint "$(PreparingRuntime)"
    nsExec::Exec '"$INSTDIR\andruna-sysd.exe" --prepare-runtime'
    Pop $0
    ${If} $0 != 0
      DetailPrint "$(PrepareRuntimeFailed)"
    ${EndIf}
  !endif

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Andruna contributors"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${MANAGER_EXE},0"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\${UNINSTALLER}"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\${UNINSTALLER}" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Function un.onInit
  ; The uninstaller removes only the folder it was installed into.
  ${IfNot} ${FileExists} "$INSTDIR\${UNINSTALLER}"
    Abort
  ${EndIf}
FunctionEnd

; 1 when the user chose to remove the Android apps and their data.
Var RemoveData

Section "Uninstall"
  SetShellVarContext current
  !insertmacro StopAndruna

  ; Installed Android apps, their data and the keystore live in
  ; %LOCALAPPDATA%\Andruna (P-4). They are kept unless the user asks to
  ; remove them; a silent uninstall keeps them. The question comes first,
  ; because removing the keystore's keys needs sysd from the install folder.
  StrCpy $RemoveData 0
  ${If} ${FileExists} "$LOCALAPPDATA\Andruna\*.*"
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "$(RemoveDataQuestion)" /SD IDNO IDNO keep_data
      StrCpy $RemoveData 1
    keep_data:
  ${EndIf}

  ; The manager removes its Windows notification registration.
  ${If} ${FileExists} "$INSTDIR\${MANAGER_EXE}"
    ExecWait '"$INSTDIR\${MANAGER_EXE}" --unregister'
  ${EndIf}
  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  ; The Start menu shortcuts and "Installed apps" entries of Android apps
  ; (ADR 0027) start andruna-launch.exe from this folder; without it they
  ; would be broken, so they go with it (the apps' files and data stay
  ; unless the user removes them below). The manager's notification
  ; registration, which --unregister leaves, goes too.
  ${If} ${FileExists} "$INSTDIR\uninstall-cleanup.ps1"
    nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\uninstall-cleanup.ps1" -InstallDir "$INSTDIR"'
    Pop $0
  ${EndIf}
  ; With the data go the keys the keystore holds for the apps in the TPM
  ; and in the software key storage provider (ADR 0091); kept data keeps
  ; them, so the keystore opens again after a reinstall. sysd of this
  ; folder was stopped above (it would make a new wrapping key when it
  ; opens the keystore); stopping again covers one started meanwhile.
  ${If} $RemoveData == 1
  ${AndIf} ${FileExists} "$INSTDIR\andruna-sysd.exe"
    !insertmacro StopAndruna
    nsExec::ExecToLog '"$INSTDIR\andruna-sysd.exe" --remove-keystore-keys'
    Pop $0
    ; The AppContainer profiles of the apps live in the registry and in
    ; %LOCALAPPDATA%\Packages, outside the data folder: they go before it
    ; (ADR 0162).
    nsExec::ExecToLog '"$INSTDIR\andruna-sysd.exe" --remove-profiles'
    Pop $0
  ${EndIf}
  RMDir /r "$INSTDIR"
  DeleteRegKey HKCU "${UNINST_KEY}"

  !insertmacro UnregisterType ".apk"
  !insertmacro UnregisterType ".apks"
  !insertmacro UnregisterType ".xapk"
  !insertmacro UnregisterType ".apkm"
  DeleteRegKey HKCU "${CLASSES}\${PROGID}"
  DeleteRegKey HKCU "${CLASSES}\Applications\${MANAGER_EXE}"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'

  ${If} $RemoveData == 1
    RMDir /r "$LOCALAPPDATA\Andruna"
  ${EndIf}
SectionEnd
