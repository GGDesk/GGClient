; GGDesk Kiosk NSIS installer hooks.
;
; The installer installs the kiosk under $INSTDIR and the agent service files
; under %ProgramFiles%\GGClient. On first install it seeds
; %ProgramData%\GGClient\agent.toml from the bundled template without
; overwriting an existing administrator configuration, registers the
; GGClientAgent service, and starts it. Uninstall stops/removes the service and
; removes the Program Files agent files while preserving ProgramData state.

Var GgClientAgentDir
Var GgClientProgramData
Var GgClientConfigPath
Var GgClientConfigHandle
Var GgClientExitCode
Var GgClientOutput
Var GgClientSidLen

!macro NSIS_HOOK_PREINSTALL
  ; Stop the agent service before replacing its Program Files binary (upgrades).
  nsExec::ExecToLog 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "if (Get-Service -Name GGClientAgent -ErrorAction SilentlyContinue) { Stop-Service -Name GGClientAgent -Force -ErrorAction Stop }"'
  Pop $GgClientExitCode

  ; The kiosk close guard can block Restart Manager/WM_CLOSE; end it explicitly
  ; so the kiosk executable and bundled resources can be replaced.
  nsExec::ExecToLog 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "Stop-Process -Name ggclient-kiosk -Force -ErrorAction SilentlyContinue"'
  Pop $GgClientExitCode
!macroend

!macro NSIS_HOOK_POSTINSTALL
  StrCpy $GgClientAgentDir "$PROGRAMFILES64\GGClient"
  ReadEnvStr $GgClientProgramData "PROGRAMDATA"
  ${If} $GgClientProgramData == ""
    StrCpy $GgClientProgramData "C:\ProgramData"
  ${EndIf}
  StrCpy $GgClientConfigPath "$GgClientProgramData\GGClient\agent.toml"

  ; Install the agent service binary and configuration template.
  CreateDirectory "$GgClientAgentDir"
  CopyFiles /SILENT "$INSTDIR\resources\ggclient-agent.exe" "$GgClientAgentDir"
  CopyFiles /SILENT "$INSTDIR\resources\agent.toml.example" "$GgClientAgentDir"

  ${IfNot} ${FileExists} "$GgClientAgentDir\ggclient-agent.exe"
    DetailPrint "GGClient Agent binary was not installed to $GgClientAgentDir"
    SetErrors
    SetErrorLevel 2
    ${IfNot} ${Silent}
      MessageBox MB_ICONSTOP "GGDesk Kiosk was installed, but the GGClient Agent binary is missing from $GgClientAgentDir."
    ${EndIf}
  ${Else}
    ; Seed the service configuration only when no administrator config exists.
    ${IfNot} ${FileExists} "$GgClientConfigPath"
      CreateDirectory "$GgClientProgramData\GGClient"
      CopyFiles /SILENT "$GgClientAgentDir\agent.toml.example" "$GgClientProgramData\GGClient"
      Rename "$GgClientProgramData\GGClient\agent.toml.example" "$GgClientConfigPath"
      FileOpen $GgClientConfigHandle "$GgClientConfigPath" a
      ${IfNot} ${Errors}
        FileWrite $GgClientConfigHandle "$\r$\n"
        FileWrite $GgClientConfigHandle "# Added by the GGDesk Kiosk installer for first-run setup.$\r$\n"
        FileWrite $GgClientConfigHandle "kiosk_exe = '$INSTDIR\ggclient-kiosk.exe'$\r$\n"

        ; Allow the installing interactive user's kiosk process (including an
        ; unelevated filtered-admin token) to use the kiosk pipe. Lockdown apply
        ; later records the dedicated kiosk account SID, which overrides this.
        nsExec::ExecToStack 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "[System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value"'
        Pop $GgClientExitCode
        Pop $GgClientOutput
        ${If} $GgClientExitCode == 0
          StrLen $GgClientSidLen $GgClientOutput
          ${If} $GgClientSidLen > 2
            StrCpy $GgClientOutput $GgClientOutput -2
          ${EndIf}
          ${If} $GgClientOutput != ""
            FileWrite $GgClientConfigHandle "kiosk_sid = '$GgClientOutput'$\r$\n"
          ${EndIf}
        ${Else}
          DetailPrint "Could not resolve the installing user SID; kiosk_sid was not seeded."
        ${EndIf}
        FileClose $GgClientConfigHandle
      ${Else}
        DetailPrint "Could not append kiosk pipe settings to $GgClientConfigPath"
      ${EndIf}
    ${Else}
      DetailPrint "Keeping existing GGClient Agent configuration at $GgClientConfigPath"
    ${EndIf}

    ; If an earlier installation left local pairing state, offer a clean reset
    ; so the kiosk opens the first-run setup (workspace + 6-digit pairing code)
    ; instead of the customer sign-in screen. Silent installs keep existing data.
    ${IfNot} ${Silent}
      ${If} ${FileExists} "$GgClientProgramData\GGClient\agent.db"
      ${OrIf} ${FileExists} "$GgClientProgramData\GGClient\device-token.dpapi"
        MessageBox MB_YESNO|MB_ICONQUESTION "GGDesk found saved station data from an earlier installation on this PC.$\r$\n$\r$\nYes: reset the saved pairing and show first-run setup (workspace and 6-digit pairing code).$\r$\nNo: keep the existing pairing and go straight to the customer sign-in screen."
        Pop $GgClientExitCode
        ${If} $GgClientExitCode == IDYES
          Delete "$GgClientProgramData\GGClient\agent.db"
          Delete "$GgClientProgramData\GGClient\agent.db-wal"
          Delete "$GgClientProgramData\GGClient\agent.db-shm"
          Delete "$GgClientProgramData\GGClient\device-token.dpapi"
          DetailPrint "Reset saved GGDesk station pairing data for first-run setup"
        ${Else}
          DetailPrint "Keeping existing GGDesk station pairing data"
        ${EndIf}
      ${EndIf}
    ${EndIf}

    ; Register (or idempotently update) and start the LocalSystem service.
    nsExec::ExecToStack '"$GgClientAgentDir\ggclient-agent.exe" install'
    Pop $GgClientExitCode
    Pop $GgClientOutput
    ${If} $GgClientExitCode != 0
      DetailPrint "GGClientAgent service registration failed: $GgClientOutput"
      SetErrors
      SetErrorLevel 2
      ${IfNot} ${Silent}
        MessageBox MB_ICONEXCLAMATION|MB_OK "GGDesk Kiosk was installed, but the GGClientAgent service could not be registered. Run '$GgClientAgentDir\ggclient-agent.exe' install from an elevated prompt and check $GgClientConfigPath."
      ${EndIf}
    ${Else}
      nsExec::ExecToStack "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command $\"Start-Service -Name GGClientAgent -ErrorAction Stop; Start-Sleep -Milliseconds 1500; if ((Get-Service -Name GGClientAgent).Status -ne 'Running') { exit 1 }$\""
      Pop $GgClientExitCode
      Pop $GgClientOutput
      ${If} $GgClientExitCode != 0
        DetailPrint "GGClientAgent service start failed: $GgClientOutput"
        SetErrors
        SetErrorLevel 2
        ${IfNot} ${Silent}
          MessageBox MB_ICONEXCLAMATION|MB_OK "GGDesk Kiosk and the GGClientAgent service were installed, but the service could not start. Check $GgClientConfigPath, then run Start-Service GGClientAgent from an elevated prompt."
        ${EndIf}
      ${Else}
        DetailPrint "GGClientAgent service registered and started"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop the kiosk (its close guard may block Restart Manager) and the agent.
  nsExec::ExecToLog 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "Stop-Process -Name ggclient-kiosk -Force -ErrorAction SilentlyContinue"'
  Pop $GgClientExitCode
  nsExec::ExecToLog 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "if (Get-Service -Name GGClientAgent -ErrorAction SilentlyContinue) { Stop-Service -Name GGClientAgent -Force -ErrorAction SilentlyContinue }"'
  Pop $GgClientExitCode

  ; Remove the service registration, then the Program Files agent directory.
  ; ProgramData state and configuration are intentionally preserved.
  ${If} ${FileExists} "$PROGRAMFILES64\GGClient\ggclient-agent.exe"
    nsExec::ExecToStack '"$PROGRAMFILES64\GGClient\ggclient-agent.exe" uninstall'
    Pop $GgClientExitCode
    Pop $GgClientOutput
    DetailPrint "GGClientAgent uninstall exited with $GgClientExitCode: $GgClientOutput"
  ${Else}
    nsExec::ExecToLog '"$SYSDIR\sc.exe" stop GGClientAgent'
    Pop $GgClientExitCode
    nsExec::ExecToLog '"$SYSDIR\sc.exe" delete GGClientAgent'
    Pop $GgClientExitCode
  ${EndIf}

  Delete /REBOOTOK "$PROGRAMFILES64\GGClient\ggclient-agent.exe"
  Delete /REBOOTOK "$PROGRAMFILES64\GGClient\agent.toml.example"
  RMDir /REBOOTOK "$PROGRAMFILES64\GGClient"
!macroend
