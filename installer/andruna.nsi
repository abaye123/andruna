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
; tests/installer/run.ps1 also defines UNINST_KEY, CLASSES, PROGID, SHORTCUT
; and DATA_DIR, so its installers never touch an installed Andruna.
;
; Command line, besides NSIS's /S (silent) and /D=<folder> (last, unquoted),
; used by the manager's updater (ADR 0193). An installed manager starts the
; installers of later versions with these, so every later installer must
; keep understanding them (README.md, "Updates"):
;   /UPDATE        no welcome, terms and finish pages; how it ended is written
;                  to result.ini next to the installer
;   /RESTART       starts the manager at the end, also when the update failed
;   /IFIDLE        gives up when Andruna or an app is open after unpacking
;   /LANG=<id>     the language of the window (1033, 1037)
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
!ifndef UNINST_KEY
  !define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Andruna"
  ; The file type of Android packages (P-3); per user, in HKCU\Software\Classes.
  !define PROGID "Andruna.Package"
  !define CLASSES "Software\Classes"
  !define SHORTCUT "$SMPROGRAMS\${PRODUCT}.lnk"
  !define DATA_DIR "$LOCALAPPDATA\Andruna"
!endif

!ifdef SIGN_CMD
  !uninstfinalize '${SIGN_CMD}' = 0
  !finalize '${SIGN_CMD}' = 0
!endif

Name "${PRODUCT}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Andruna"
ShowInstDetails nevershow
; A file that cannot be written ends the installation. Skipping it, which is
; also what a silent installation would do, leaves a mix of two versions.
AllowSkipFiles off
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

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipInUpdate
!insertmacro MUI_PAGE_WELCOME
; The terms (ADR 0174, ADR 0182): the automatic reports about the
; "installed from Google Play" setting and what microG, on by default,
; sends to Google; shown before anything is installed. The same text
; is in docs/user/<language>/terms.md.
; An update skips them: the user accepted them for the installed version, and
; they stay in the manager under Settings, About.
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipInUpdate
!define MUI_PAGE_HEADER_TEXT "$(TermsTitle)"
!define MUI_PAGE_HEADER_SUBTEXT "$(TermsSubtitle)"
!define MUI_LICENSEPAGE_TEXT_TOP "$(TermsTop)"
!define MUI_LICENSEPAGE_TEXT_BOTTOM "$(TermsBottom)"
!insertmacro MUI_PAGE_LICENSE "$(TermsFile)"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipInUpdate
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

; The unpacked size of each stage in MiB (build.ps1); 0 skips the files'
; part of the free space check.
!ifndef STAGE_X64_MB
  !define STAGE_X64_MB 0
!endif
!ifndef STAGE_ARM64_MB
  !define STAGE_ARM64_MB 0
!endif
; What preparing the runtime needs on the install drive after unpacking: the
; boot image and the framework's extension written on the PC (64 and 256 MiB
; at most) and the 1 GiB andruna-sysd keeps free while it writes them
; (crates/andruna-sysd/src/runtime.rs, ADR 0221).
!define RUNTIME_SPACE_MB 1344
; andruna-sysd --prepare-runtime's exit codes for too little disk space and
; too little memory (EXIT_NO_SPACE, EXIT_NO_MEMORY in
; crates/andruna-sysd/src/lib.rs).
!define PREPARE_NO_SPACE 5
!define PREPARE_NO_MEMORY 6

; 1 with /UPDATE, /RESTART and /IFIDLE.
Var Update
Var Restart
Var IfIdle
; Where the files are unpacked: the install folder, or a folder next to it.
Var Target

; The installer's step log (ADR 0221): a timestamped line per step with the
; free space on the install drive and on the drive of $TEMP, so a report
; shows where an installation stopped. One line is opened, written and
; closed at a time, so the lines before a crash or a full disk stay. Past
; INSTALLER_LOG_MAX bytes the log becomes installer.1.log (one older copy).
!define INSTALLER_LOG_DIR "${DATA_DIR}\logs"
!define INSTALLER_LOG "${INSTALLER_LOG_DIR}\installer.log"
!define INSTALLER_LOG_MAX 262144

!macro Log TEXT
  Push `${TEXT}`
  Call WriteLog
!macroend

; Writes the text on the stack as one line. Keeps every register.
Function WriteLog
  Exch $R9
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  Push $6
  Push $R7
  Push $R8
  ClearErrors
  CreateDirectory "${INSTALLER_LOG_DIR}"
  ; The size check: the log as it is now, from its end.
  ClearErrors
  FileOpen $R8 "${INSTALLER_LOG}" a
  ${IfNot} ${Errors}
    FileSeek $R8 0 END $R7
    FileClose $R8
    ${If} $R7 > ${INSTALLER_LOG_MAX}
      Delete "${INSTALLER_LOG_DIR}\installer.1.log"
      Rename "${INSTALLER_LOG}" "${INSTALLER_LOG_DIR}\installer.1.log"
    ${EndIf}
  ${EndIf}
  ; Free MiB on the install drive ($R7) and on the drive of $TEMP ($R8).
  ${GetRoot} "$INSTDIR" $0
  ClearErrors
  ${DriveSpace} "$0\" "/D=F /S=M" $R7
  ${If} ${Errors}
    StrCpy $R7 "?"
  ${EndIf}
  ${GetRoot} "$TEMP" $0
  ClearErrors
  ${DriveSpace} "$0\" "/D=F /S=M" $R8
  ${If} ${Errors}
    StrCpy $R8 "?"
  ${EndIf}
  StrCpy $6 "free=$R7 MB, temp-free=$R8 MB"
  ${GetTime} "" "L" $0 $1 $2 $3 $4 $5 $R7
  ClearErrors
  FileOpen $R8 "${INSTALLER_LOG}" a
  ${IfNot} ${Errors}
    FileSeek $R8 0 END
    FileWrite $R8 "$2-$1-$0 $4:$5:$R7 ${VERSION} [$6] $R9$\r$\n"
    FileClose $R8
  ${EndIf}
  ClearErrors
  Pop $R8
  Pop $R7
  Pop $6
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
  Pop $R9
FunctionEnd

; How the update ended, for the manager that started it (ADR 0193).
!macro Result STATUS
  ${If} $Update == 1
    WriteINIStr "$EXEDIR\result.ini" "result" "status" "${STATUS}"
  ${EndIf}
!macroend

!macro HasOption NAME VAR
  ClearErrors
  ${GetOptions} "$R0" "${NAME}" $R1
  ${If} ${Errors}
    StrCpy ${VAR} 0
  ${Else}
    StrCpy ${VAR} 1
  ${EndIf}
!macroend

Function SkipInUpdate
  ${If} $Update == 1
    Abort
  ${EndIf}
FunctionEnd

Function RestartManager
  ${If} $Restart == 1
  ${AndIf} ${FileExists} "$INSTDIR\${MANAGER_EXE}"
    Exec '"$INSTDIR\${MANAGER_EXE}"'
  ${EndIf}
FunctionEnd

Function .onInstSuccess
  !insertmacro Log "end: ok"
  Call RestartManager
FunctionEnd

; A file could not be unpacked (a full disk) or the user gave up. Files next
; to the install folder are of no use any more; the installed version is as
; it was. result.ini still says "started", which the manager takes as failed.
Function .onInstFailed
  !insertmacro Log "end: failed (a file could not be written, or the user cancelled); removing $Target"
  ${If} $Target != ""
  ${AndIf} $Target != $INSTDIR
    SetOutPath "$TEMP"
    RMDir /r "$Target"
  ${EndIf}
  Call RestartManager
FunctionEnd

Function .onInit
  ${GetParameters} $R0
  !insertmacro HasOption "/UPDATE" $Update
  !insertmacro HasOption "/RESTART" $Restart
  !insertmacro HasOption "/IFIDLE" $IfIdle
  ClearErrors
  ${GetOptions} "$R0" "/LANG=" $R1
  ${IfNot} ${Errors}
    ${If} $R1 == ${LANG_ENGLISH}
    ${OrIf} $R1 == ${LANG_HEBREW}
      StrCpy $LANGUAGE $R1
    ${EndIf}
  ${EndIf}
  !insertmacro Result "started"
  !insertmacro Log "start: $EXEPATH, parameters [$R0], to $INSTDIR, temp $TEMP"

  ; One installer at a time: two would unpack into the same folder and
  ; remove each other's files.
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\AndrunaSetup") p .r1 ?e'
  Pop $0
  ${If} $0 == 183
    !insertmacro Log "end: another installer runs"
    MessageBox MB_OK|MB_ICONSTOP "$(InstallerRunning)" /SD IDOK
    !insertmacro Result "busy-installer"
    SetErrorLevel 4
    Quit
  ${EndIf}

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
; SYSD is an andruna-sysd.exe that knows --stop-folder: the one being
; installed (in $Target) or the installed one in the uninstaller. It is a
; signed program of the product, so a policy that blocks PowerShell scripts
; does not stop it.
; Only when there is no such sysd (a folder an interrupted installation
; left, or a version from before --stop-folder) PowerShell is the fallback:
; a single command, which a script execution policy does not block. The
; installer is a 32-bit program, so $SYSDIR is SysWOW64 and this
; PowerShell is 32-bit: Get-Process gives it no path for 64-bit processes,
; so the processes are found by their executable path through CIM
; (Win32_Process), which works from either.
!macro StopAndruna SYSD
  StrCpy $0 "none"
  ${If} ${FileExists} "${SYSD}"
    nsExec::Exec '"${SYSD}" --stop-folder "$INSTDIR"'
    Pop $0
    !ifndef __UNINSTALL__
      !insertmacro Log "stop-folder by ${SYSD}: exit $0"
    !endif
  ${EndIf}
  ${If} $0 != 0
    nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -like \"$INSTDIR\*\" } | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"'
    Pop $0
    !ifndef __UNINSTALL__
      !insertmacro Log "stop by PowerShell: exit $0"
    !endif
  ${EndIf}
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
  ; Enough free space for the files and the runtime, checked before anything
  ; changes, so a full disk leaves the installed version as it is.
  ${If} ${IsNativeARM64}
    StrCpy $R0 ${STAGE_ARM64_MB}
  ${Else}
    StrCpy $R0 ${STAGE_X64_MB}
  ${EndIf}
  !ifdef RUNTIME
    IntOp $R0 $R0 + ${RUNTIME_SPACE_MB}
  !endif
  ${GetRoot} "$INSTDIR" $R1
  !insertmacro Log "space check: $R0 MB needed on $R1"
  ClearErrors
  ${DriveSpace} "$R1\" "/D=F /S=M" $R2
  ${IfNot} ${Errors}
  ${AndIf} $R2 < $R0
    !insertmacro Log "end: not enough space ($R2 MB free)"
    MessageBox MB_OK|MB_ICONSTOP "$(NotEnoughSpace)" /SD IDOK
    !insertmacro Result "no-space"
    SetErrorLevel 3
    Call RestartManager
    Quit
  ${EndIf}
  ; Over an installed Andruna everything is unpacked next to it, and then the
  ; two folders change places. Until then the installed version stays whole
  ; and works, and nothing of it stays in the new one (a boot image written
  ; for the previous runtime, a library of the previous build). What an
  ; interrupted installation left is removed first.
  SetOutPath "$TEMP"
  StrCpy $Target "$INSTDIR"
  ${If} ${FileExists} "$INSTDIR\${UNINSTALLER}"
    StrCpy $Target "$INSTDIR.new"
    ${If} ${FileExists} "$INSTDIR.new\*.*"
    ${OrIf} ${FileExists} "$INSTDIR.old\*.*"
      !insertmacro Log "removing what an earlier installation left"
    ${EndIf}
    RMDir /r "$INSTDIR.new"
    RMDir /r "$INSTDIR.old"
  ${Else}
    !insertmacro StopAndruna "$INSTDIR\andruna-sysd.exe"
    RMDir /r "$INSTDIR\art"
    RMDir /r "$INSTDIR\system"
  ${EndIf}
  !insertmacro Log "unpacking into $Target"
  SetOutPath "$Target"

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

  WriteUninstaller "$Target\${UNINSTALLER}"
  ${GetSize} "$Target" "/S=0M" $R3 $R4 $R5
  !insertmacro Log "unpacked: $R3 MB, $R4 files"

  ; A folder that is a program's current one cannot be renamed.
  SetOutPath "$TEMP"
  ${If} $Target != $INSTDIR
    ${If} $IfIdle == 1
      ; Something may have been opened while the files were unpacked: the
      ; installed manager looks (exit code 10), and the update waits again.
      ExecWait '"$INSTDIR\${MANAGER_EXE}" --may-update' $0
      !insertmacro Log "may-update: exit $0"
      ${If} $0 == 10
        RMDir /r "$Target"
        !insertmacro Result "busy"
        Quit
      ${EndIf}
    ${EndIf}

    swap:
    ; A virus scanner may hold a file for a moment: tried for several seconds.
    StrCpy $1 0
    ${Do}
      ; Looking for processes takes seconds on a busy PC, so not every time.
      ${If} $1 == 0
      ${OrIf} $1 == 5
        ; The sysd being installed: the installed one may be older.
        !insertmacro StopAndruna "$Target\andruna-sysd.exe"
      ${EndIf}
      ClearErrors
      Rename "$INSTDIR" "$INSTDIR.old"
      ${IfNot} ${Errors}
        ${ExitDo}
      ${EndIf}
      IntOp $1 $1 + 1
      Sleep 500
    ${LoopUntil} $1 >= 10
    ${If} $1 < 10
      ; The new files are the ones a scanner looks at now.
      StrCpy $2 0
      ${Do}
        ClearErrors
        Rename "$Target" "$INSTDIR"
        ${IfNot} ${Errors}
          ${ExitDo}
        ${EndIf}
        IntOp $2 $2 + 1
        Sleep 500
      ${LoopUntil} $2 >= 20
      ${If} $2 >= 20
        ; The installed version goes back to its place.
        Rename "$INSTDIR.old" "$INSTDIR"
        StrCpy $1 10
      ${EndIf}
    ${EndIf}
    ${If} $1 >= 10
      !insertmacro Log "swap failed: the folder is in use"
      ${If} $Update == 0
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(FilesInUse)" /SD IDCANCEL IDRETRY swap
      ${EndIf}
      RMDir /r "$Target"
      !insertmacro Result "in-use"
      SetErrorLevel 2
      Call RestartManager
      Quit
    ${EndIf}
    !insertmacro Log "swapped after $1 tries; removing the previous version"
    RMDir /r "$INSTDIR.old"
  ${EndIf}
  CreateShortcut "${SHORTCUT}" "$INSTDIR\${MANAGER_EXE}"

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
    ; again in the background when it starts. andruna-sysd bounds the time,
    ; memory and disk space it takes and logs each step to
    ; %LOCALAPPDATA%\Andruna\logs\sysd.log (ADR 0221). Too little space or
    ; memory is something the user can change, so it is said; an update
    ; started by the manager does not stop to say it.
    DetailPrint "$(PreparingRuntime)"
    !insertmacro Log "prepare-runtime"
    nsExec::Exec '"$INSTDIR\andruna-sysd.exe" --prepare-runtime'
    Pop $0
    !insertmacro Log "prepare-runtime: exit $0"
    ${If} $0 == ${PREPARE_NO_SPACE}
    ${AndIf} $Update == 0
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(RuntimeNoSpace)" /SD IDOK
    ${ElseIf} $0 == ${PREPARE_NO_MEMORY}
    ${AndIf} $Update == 0
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(RuntimeNoMemory)" /SD IDOK
    ${ElseIf} $0 != 0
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
  !insertmacro Result "ok"
SectionEnd

Function un.onInit
  ; The uninstaller removes only the folder it was installed into.
  ${IfNot} ${FileExists} "$INSTDIR\${UNINSTALLER}"
    Abort
  ${EndIf}
FunctionEnd

; 1 when the user chose to remove the Android apps and their data.
Var RemoveData

; Removes a folder. Another program, such as a virus scanner, may hold a file
; of it for a moment: tried again for 10 seconds, as the update does.
!macro RemoveFolder PATH
  StrCpy $1 0
  ${Do}
    RMDir /r "${PATH}"
    ${IfNot} ${FileExists} "${PATH}\*.*"
      ${ExitDo}
    ${EndIf}
    IntOp $1 $1 + 1
    Sleep 500
  ${LoopUntil} $1 >= 20
!macroend

Section "Uninstall"
  SetShellVarContext current
  !insertmacro StopAndruna "$INSTDIR\andruna-sysd.exe"

  ; Installed Android apps, their data and the keystore live in
  ; %LOCALAPPDATA%\Andruna (P-4). They are kept unless the user asks to
  ; remove them; a silent uninstall keeps them. The question comes first,
  ; because removing the keystore's keys needs sysd from the install folder.
  StrCpy $RemoveData 0
  ; The updater's folder holds a downloaded installer, not the user's data.
  RMDir /r "${DATA_DIR}\updates"
  ${If} ${FileExists} "${DATA_DIR}\*.*"
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "$(RemoveDataQuestion)" /SD IDNO IDNO keep_data
      StrCpy $RemoveData 1
    keep_data:
  ${EndIf}

  ; The manager removes its Windows notification registration.
  ${If} ${FileExists} "$INSTDIR\${MANAGER_EXE}"
    ExecWait '"$INSTDIR\${MANAGER_EXE}" --unregister'
  ${EndIf}
  Delete "${SHORTCUT}"
  ; The Start menu shortcuts and "Installed apps" entries of Android apps
  ; (ADR 0027) start andruna-launch.exe from this folder; without it they
  ; would be broken, so they go with it (the apps' files and data stay
  ; unless the user removes them below). The manager's notification
  ; registration, which --unregister leaves, goes too. sysd does this, not a
  ; PowerShell script, which a policy on a managed PC may block
  ; (crates/andruna-sysd/src/uninstall.rs).
  ${If} ${FileExists} "$INSTDIR\andruna-sysd.exe"
    nsExec::ExecToLog '"$INSTDIR\andruna-sysd.exe" --remove-registrations "$INSTDIR"'
    Pop $0
  ${EndIf}
  ; An app's alarm may have started sysd again until its task went with the
  ; registrations (ADR 0234).
  !insertmacro StopAndruna "$INSTDIR\andruna-sysd.exe"
  ; With the data go the keys the keystore holds for the apps in the TPM
  ; and in the software key storage provider (ADR 0091); kept data keeps
  ; them, so the keystore opens again after a reinstall. sysd of this
  ; folder was stopped above (it would make a new wrapping key when it
  ; opens the keystore).
  ${If} $RemoveData == 1
  ${AndIf} ${FileExists} "$INSTDIR\andruna-sysd.exe"
    nsExec::ExecToLog '"$INSTDIR\andruna-sysd.exe" --remove-keystore-keys'
    Pop $0
    ; The AppContainer profiles of the apps live in the registry and in
    ; %LOCALAPPDATA%\Packages, outside the data folder: they go before it
    ; (ADR 0162).
    nsExec::ExecToLog '"$INSTDIR\andruna-sysd.exe" --remove-profiles'
    Pop $0
  ${EndIf}
  !insertmacro RemoveFolder "$INSTDIR"
  !insertmacro RemoveFolder "$INSTDIR.new"
  !insertmacro RemoveFolder "$INSTDIR.old"
  DeleteRegKey HKCU "${UNINST_KEY}"

  !insertmacro UnregisterType ".apk"
  !insertmacro UnregisterType ".apks"
  !insertmacro UnregisterType ".xapk"
  !insertmacro UnregisterType ".apkm"
  DeleteRegKey HKCU "${CLASSES}\${PROGID}"
  DeleteRegKey HKCU "${CLASSES}\Applications\${MANAGER_EXE}"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'

  ${If} $RemoveData == 1
    !insertmacro RemoveFolder "${DATA_DIR}"
  ${EndIf}
SectionEnd
