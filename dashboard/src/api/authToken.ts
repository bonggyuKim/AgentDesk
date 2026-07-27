import { STORAGE_KEYS } from "../lib/storageKeys";

/**
 * Bearer token used to reach the control plane when `server.auth_token` is
 * configured. Loopback-only installs leave it unset and every request passes
 * through unauthenticated (see `auth_middleware` in `src/server/routes/auth.rs`).
 *
 * Once the server binds a non-loopback host, that middleware requires the token
 * on every `/api/*` path except `/health` and `/auth/session`, and `/ws`
 * requires it as a `?token=` query parameter. The dashboard had no way to send
 * either, so enabling auth used to break the UI outright.
 *
 * Onboarding a phone should not require typing a long token into a mobile
 * keyboard, so `consumeTokenFromLocation` accepts it once via URL fragment
 * (`http://host:8791/#token=...`), persists it, and strips it from the address
 * bar. The fragment is used rather than a query string because fragments are
 * never sent to the server and stay out of access logs.
 */

let cachedToken: string | null = null;
let cacheLoaded = false;

function storage(): Storage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    // Private-mode / blocked-storage browsers throw on property access.
    return null;
  }
}

export function getAuthToken(): string | null {
  if (cacheLoaded) return cachedToken;
  const raw = storage()?.getItem(STORAGE_KEYS.authToken) ?? null;
  cachedToken = raw && raw.trim().length > 0 ? raw.trim() : null;
  cacheLoaded = true;
  return cachedToken;
}

export function setAuthToken(token: string | null): void {
  const normalized = token && token.trim().length > 0 ? token.trim() : null;
  cachedToken = normalized;
  cacheLoaded = true;
  const store = storage();
  if (!store) return;
  if (normalized) store.setItem(STORAGE_KEYS.authToken, normalized);
  else store.removeItem(STORAGE_KEYS.authToken);
}

export function clearAuthToken(): void {
  setAuthToken(null);
}

/**
 * Reads `#token=...` from the current URL, persists it, and rewrites the URL
 * without the fragment so the token is not left in the address bar or in
 * browser history. Returns true when a token was adopted.
 *
 * Call once during startup, before the first request is issued.
 */
export function consumeTokenFromLocation(): boolean {
  if (typeof window === "undefined") return false;
  const hash = window.location.hash;
  if (!hash || hash.length < 2) return false;

  const params = new URLSearchParams(hash.startsWith("#") ? hash.slice(1) : hash);
  const token = params.get("token");
  if (!token || token.trim().length === 0) return false;

  setAuthToken(token);

  params.delete("token");
  const remaining = params.toString();
  const cleaned = `${window.location.pathname}${window.location.search}${
    remaining.length > 0 ? `#${remaining}` : ""
  }`;
  window.history.replaceState(null, "", cleaned);
  return true;
}

/** Adds the `Authorization` header when a token is configured. */
export function withAuthHeaders(headers: HeadersInit | undefined): HeadersInit | undefined {
  const token = getAuthToken();
  if (!token) return headers;
  return { ...(headers as Record<string, string> | undefined), Authorization: `Bearer ${token}` };
}

/** Appends `token=` to a `/ws` URL when a token is configured. */
export function withAuthQuery(url: string): string {
  const token = getAuthToken();
  if (!token) return url;
  return `${url}${url.includes("?") ? "&" : "?"}token=${encodeURIComponent(token)}`;
}
