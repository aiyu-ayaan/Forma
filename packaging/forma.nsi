; Installer for Windows. It installs for the current user, so it needs no administrator rights.
; Images and devices stay when Forma is removed.
Unicode true
!include MUI2.nsh
!include WinMessages.nsh

!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Forma"

Name "Forma"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Forma"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ICON "..\assets\logo\kit\favicon.ico"
!define MUI_UNICON "..\assets\logo\kit\favicon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\formaw.exe"
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Adds the folder to the PATH of the user or takes it out. NSIS cuts long texts, which would destroy a long PATH, so
; PowerShell does it. It keeps variables like %USERPROFILE% as they are.
!macro ChangePath ACTION
    InitPluginsDir
    File "/oname=$PLUGINSDIR\path.ps1" "path.ps1"
    nsExec::ExecToLog 'powershell -NoProfile -ExecutionPolicy Bypass -File "$PLUGINSDIR\path.ps1" ${ACTION} "$INSTDIR"'
    Pop $0
    SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=2000
!macroend

Section
    SetOutPath "$INSTDIR"
    ClearErrors
    File "${BUILD}\forma.exe"
    IfErrors 0 +3
        MessageBox MB_ICONSTOP "Forma is running. Close its windows and start the installer again." /SD IDOK
        Abort
    File "${BUILD}\formaw.exe"
    File "/oname=forma.ico" "..\assets\logo\kit\favicon.ico"
    File "..\LICENSE"
    WriteUninstaller "$INSTDIR\uninstall.exe"
    CreateShortcut "$SMPROGRAMS\Forma.lnk" "$INSTDIR\formaw.exe" "" "$INSTDIR\forma.ico"
    WriteRegStr HKCU "${KEY}" "DisplayName" "Forma"
    WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\forma.ico"
    WriteRegStr HKCU "${KEY}" "Publisher" "aiyu-ayaan"
    WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKCU "${KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
    !insertmacro ChangePath add
SectionEnd

Section Uninstall
    ClearErrors
    Delete "$INSTDIR\forma.exe"
    IfErrors 0 +3
        MessageBox MB_ICONSTOP "Forma is running. Close its windows and try again." /SD IDOK
        Abort
    !insertmacro ChangePath remove
    Delete "$INSTDIR\formaw.exe"
    Delete "$INSTDIR\forma.ico"
    Delete "$INSTDIR\LICENSE"
    Delete "$INSTDIR\uninstall.exe"
    RMDir "$INSTDIR"
    Delete "$SMPROGRAMS\Forma.lnk"
    DeleteRegKey HKCU "${KEY}"
SectionEnd
