import { useCallback, useEffect, useRef, useState } from "react";
import type { Customer } from "./lib/types";
import { createBackend, isPreviewHomeRequested, isPreviewMode } from "./lib/backend";
import { normalizeCustomer } from "./lib/format";
import { BootScreen } from "./components/BootScreen";
import { HomeScreen } from "./components/HomeScreen";
import { LoginScreen } from "./components/LoginScreen";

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
