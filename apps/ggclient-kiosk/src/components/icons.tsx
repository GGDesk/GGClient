
interface IconProps {
  className?: string;
}

export function BrandMark({ className }: IconProps) {
  return (
    <svg
      className={className}
      viewBox="0 0 64 64"
      role="img"
      aria-label="GGDesk"
      focusable="false"
    >
      <rect width="64" height="64" rx="17" fill="#f2f2f3" />
      <rect
        x="0.75"
        y="0.75"
        width="62.5"
        height="62.5"
        rx="16.25"
        fill="none"
        stroke="rgba(13,14,15,0.16)"
        strokeWidth="1.5"
      />
      <circle cx="32" cy="32" r="16.5" fill="none" stroke="rgba(13,14,15,0.9)" strokeWidth="3.5" />
      <path d="M27.5 22.5 42 32 27.5 41.5Z" fill="#0d0e0f" />
    </svg>
  );
}

export function PlayIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <path d="M7.2 5.3a1 1 0 0 1 1.52-.85l10.3 6.7a1 1 0 0 1 0 1.7l-10.3 6.7A1 1 0 0 1 7.2 18.7V5.3Z" fill="currentColor" />
    </svg>
  );
}

export function ArrowRightIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M4.5 12h14m0 0-5.2-5.2M18.5 12l-5.2 5.2" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function LogOutIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M14.5 8V6.2A2.2 2.2 0 0 0 12.3 4H6.2A2.2 2.2 0 0 0 4 6.2v11.6A2.2 2.2 0 0 0 6.2 20h6.1a2.2 2.2 0 0 0 2.2-2.2V16" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      <path d="M10 12h10m0 0-3.3-3.3M20 12l-3.3 3.3" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function ClockIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <circle cx="12" cy="12" r="8.25" stroke="currentColor" strokeWidth="1.9" />
      <path d="M12 7.6V12l3 1.9" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function EyeIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M2.8 12s3.3-6.1 9.2-6.1S21.2 12 21.2 12s-3.3 6.1-9.2 6.1S2.8 12 2.8 12Z" stroke="currentColor" strokeWidth="1.8" strokeLinejoin="round" />
      <circle cx="12" cy="12" r="2.7" stroke="currentColor" strokeWidth="1.8" />
    </svg>
  );
}

export function EyeOffIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M4 4.2 20 19.8" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      <path d="M9.9 6.2A9.7 9.7 0 0 1 12 5.9c5.9 0 9.2 6.1 9.2 6.1a15.6 15.6 0 0 1-2.7 3.7M14.1 17.8A9.7 9.7 0 0 1 12 18.1C6.1 18.1 2.8 12 2.8 12a15.6 15.6 0 0 1 2.7-3.7" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
      <path d="M9.9 9.9a3 3 0 0 0 4.2 4.2" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
    </svg>
  );
}

export function AlertIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M12 3.6 21.2 19.4H2.8L12 3.6Z" stroke="currentColor" strokeWidth="1.8" strokeLinejoin="round" />
      <path d="M12 9.4v4.3" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" />
      <circle cx="12" cy="16.4" r="1.05" fill="currentColor" />
    </svg>
  );
}

export function RefreshIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M19.4 12a7.4 7.4 0 1 1-2.2-5.3" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" />
      <path d="M19.6 4.2v3.6h-3.6" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function GamepadIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path
        d="M7.1 7.5h9.8c2.5 0 3.9 1.9 4.4 4.8.5 2.9.6 5.2-1.1 5.9-1.5.6-2.7-.6-3.8-2.1H7.6c-1.1 1.5-2.3 2.7-3.8 2.1-1.7-.7-1.6-3-1.1-5.9.5-2.9 1.9-4.8 4.4-4.8Z"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinejoin="round"
      />
      <path d="M7.7 10.2v3.2M6.1 11.8h3.2" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      <circle cx="15.4" cy="11.2" r="1" fill="currentColor" />
      <circle cx="17.5" cy="13.2" r="1" fill="currentColor" />
    </svg>
  );
}

export function CheckIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="m5 12.6 4.4 4.4L19.1 7.4" stroke="currentColor" strokeWidth="2.3" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function ShieldIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M12 3.2 19 6v5.3c0 4.3-2.9 7.5-7 9.5-4.1-2-7-5.2-7-9.5V6l7-2.8Z" stroke="currentColor" strokeWidth="1.8" strokeLinejoin="round" />
      <path d="m8.7 12 2.3 2.3 4.3-4.4" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function MonitorIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <rect x="3" y="4.5" width="18" height="12" rx="2.2" stroke="currentColor" strokeWidth="1.8" />
      <path d="M8.5 20h7M12 16.5V20" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
    </svg>
  );
}

export function BoltIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <path d="M13.4 2.6 5.2 13.4h5.3l-1 8 8.3-10.9h-5.4l1-7.9Z" fill="currentColor" />
    </svg>
  );
}

export function InfoIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <circle cx="12" cy="12" r="8.6" stroke="currentColor" strokeWidth="1.8" />
      <path d="M12 11v5.2" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
      <circle cx="12" cy="7.9" r="1.1" fill="currentColor" />
    </svg>
  );
}

export function WifiOffIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="M4 4.2 20 19.8" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      <path d="M4.4 9.2A11.7 11.7 0 0 1 8 7.1M12.2 6.5c2.9 0 5.6 1 7.7 2.8M7.3 12.2a7.3 7.3 0 0 1 3-1.6M16.8 12.3a7.4 7.4 0 0 0-1.9-1.3" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
      <path d="M9.7 15.1A4 4 0 0 1 12 14c.9 0 1.7.3 2.4.8" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      <circle cx="12" cy="18.3" r="1.2" fill="currentColor" />
    </svg>
  );
}

export function LockIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <rect x="4.6" y="10.4" width="14.8" height="9.6" rx="2.4" stroke="currentColor" strokeWidth="1.8" />
      <path d="M8.2 10.4V7.8a3.8 3.8 0 0 1 7.6 0v2.6" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      <path d="M12 14.3v2.1" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  );
}

export function CloseIcon({ className }: IconProps) {
  return (
    <svg className={className} viewBox="0 0 24 24" fill="none" aria-hidden="true" focusable="false">
      <path d="m6.5 6.5 11 11m0-11-11 11" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  );
}
