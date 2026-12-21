import { useCallback, useEffect, useRef, useState } from "react";
import type { Customer, MaintenanceSession, StaffUnlockResult } from "./lib/types";
import { createBackend, isPreviewHomeRequested, isPreviewMode } from "./lib/backend";
import { normalizeCustomer } from "./lib/format";
import { sessionFromLockdownStatus, sessionFromUnlock } from "./lib/maintenance";
import { BootScreen } from "./components/BootScreen";
import { HomeScreen } from "./components/HomeScreen";
import { LoginScreen } from "./components/LoginScreen";
import { MaintenanceScreen } from "./components/MaintenanceScreen";

type Phase = "booting" | "login" | "home";

const SESSION_EXPIRED_NOTICE = "Your session has expired. Please sign in again.";

export default function App() {
  // The backend is chosen once at startup: Tauri IPC inside the app, an
  // in-memory preview transport in a plain browser.
  const previewHomeRef = useRef<boolean>(isPreviewHomeRequested());
  const backendRef = useRef(createBackend({ previewHome: previewHomeRef.current }));
  const backend = backendRef.current;
  const preview = isPreviewMode();

  const [phase, setPhase] = useState<Phase>(previewHomeRef.current ? "booting" : "login");
  const [customer, setCustomer] = useState<Customer | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [maintenance, setMaintenance] = useState<MaintenanceSession | null>(null);

  // `?preview=home` (browser preview only) restores the seeded preview session.
  useEffect(() => {
    if (!previewHomeRef.current) return;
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

  if (phase === "booting") {
    return <BootScreen />;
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
      preview={preview}
      notice={notice}
      onSignedIn={handleSignedIn}
      onDismissNotice={handleDismissNotice}
    />
  );
}
