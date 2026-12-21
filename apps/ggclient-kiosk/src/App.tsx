import { useCallback, useEffect, useRef, useState } from "react";
import type { Customer, MaintenanceSession, SetupState, StaffUnlockResult } from "./lib/types";
import { createBackend, previewModeRequested } from "./lib/backend";
import { normalizeCustomer } from "./lib/format";
import { sessionFromLockdownStatus, sessionFromUnlock } from "./lib/maintenance";
import { BootScreen } from "./components/BootScreen";
import { HomeScreen } from "./components/HomeScreen";
import { LoginScreen } from "./components/LoginScreen";
import { MaintenanceScreen } from "./components/MaintenanceScreen";
import { SetupWizard } from "./components/SetupWizard";

type Phase = "booting" | "setup" | "login" | "home";

const SESSION_EXPIRED_NOTICE = "Your session has expired. Please sign in again.";

export default function App() {
  // The backend is chosen once at startup: Tauri IPC inside the app, an
  // in-memory preview transport in a plain browser. `?preview=home` skips
  // setup (seeded session); `?preview=setup` starts the first-run wizard.
  const previewModeRef = useRef<"setup" | "home" | null>(previewModeRequested());
  const backendRef = useRef(
    createBackend({
      previewHome: previewModeRef.current === "home",
      previewSetup: previewModeRef.current === "setup",
    }),
  );
  const backend = backendRef.current;

  const [phase, setPhase] = useState<Phase>("booting");
  const [setupState, setSetupState] = useState<SetupState | null>(null);
  const [customer, setCustomer] = useState<Customer | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [maintenance, setMaintenance] = useState<MaintenanceSession | null>(null);

  // Startup routing: ask the station agent whether first-run setup is needed.
  // `?preview=home` (browser preview only) keeps its seeded home/session path.
  useEffect(() => {
    if (previewModeRef.current === "home") return;
    let active = true;
    backend
      .get_setup_state()
      .then((state) => {
        if (!active) return;
        setSetupState(state);
        setPhase(state.needs_setup ? "setup" : "login");
      })
      .catch(() => {
        // If the agent can't report setup state, fall back to customer sign-in.
        if (active) setPhase("login");
      });
    return () => {
      active = false;
    };
  }, [backend]);

  // `?preview=home` restores the seeded preview session exactly as before.
  useEffect(() => {
    if (previewModeRef.current !== "home") return;
    let active = true;
    backend
      .refresh_customer()
      .then((response) => {
        if (!active) return;
        setCustomer(normalizeCustomer(response.customer));
        setPhase("home");
      })
      .catch(() => {
        if (active) setPhase("login");
      });
    return () => {
      active = false;
    };
  }, [backend]);

  // If the webview survived a reload mid-maintenance, keep the customer UI
  // hidden behind the maintenance overlay. Best-effort: if the agent can't
  // answer, the app keeps its normal behaviour.
  useEffect(() => {
    let active = true;
    backend
      .getLockdownStatus()
      .then((status) => {
        if (!active) return;
        const restored = sessionFromLockdownStatus(status);
        if (restored) setMaintenance((current) => current ?? restored);
      })
      .catch(() => {
        // Ignore: status is advisory and never blocks the launcher.
      });
    return () => {
      active = false;
    };
  }, [backend]);

  const handleSetupComplete = useCallback(() => {
    setSetupState(null);
    setNotice(null);
    setPhase("login");
  }, []);

  const handleSignedIn = useCallback((next: Customer) => {
    setCustomer(next);
    setNotice(null);
    setPhase("home");
  }, []);

  const handleCustomerUpdate = useCallback((next: Customer) => {
    setCustomer(next);
  }, []);

  const handleSessionExpired = useCallback(() => {
    setCustomer(null);
    setNotice(SESSION_EXPIRED_NOTICE);
    setPhase("login");
  }, []);

  const handleLoggedOut = useCallback(() => {
    setCustomer(null);
    setNotice(null);
    setPhase("login");
  }, []);

  const handleDismissNotice = useCallback(() => {
    setNotice(null);
  }, []);

  const handleStaffUnlocked = useCallback((result: StaffUnlockResult) => {
    setMaintenance(sessionFromUnlock(result));
  }, []);

  const handleMaintenanceExit = useCallback(() => {
    // Preview-only return path: the customer session (if any) stays as it was.
    setMaintenance(null);
  }, []);

  if (maintenance) {
    return <MaintenanceScreen backend={backend} session={maintenance} onExit={handleMaintenanceExit} />;
  }

  if (phase === "booting" || (phase === "setup" && !setupState)) {
    return <BootScreen />;
  }

  if (phase === "setup" && setupState) {
    return <SetupWizard backend={backend} initialState={setupState} onComplete={handleSetupComplete} />;
  }

  if (phase === "home" && customer) {
    return (
      <HomeScreen
        backend={backend}
        customer={customer}
        onCustomerUpdate={handleCustomerUpdate}
        onSessionExpired={handleSessionExpired}
        onLoggedOut={handleLoggedOut}
        onStaffUnlocked={handleStaffUnlocked}
      />
    );
  }

  return (
    <LoginScreen
      backend={backend}
      notice={notice}
      onSignedIn={handleSignedIn}
      onDismissNotice={handleDismissNotice}
      onStaffUnlocked={handleStaffUnlocked}
    />
  );
}
