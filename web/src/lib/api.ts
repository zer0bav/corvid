// Minimal GraphQL client: queries over HTTP, subscriptions over graphql-ws.
import { createClient, type Client } from "graphql-ws";

const TOKEN_KEY = "corvid.token";

export class ApiError extends Error {
  constructor(message: string, readonly code?: string) {
    super(message);
  }
}

async function post(query: string, variables: Record<string, unknown>, token: string | null) {
  const res = await fetch("graphql", {
    method: "POST",
    headers: { "content-type": "application/json", ...(token ? { authorization: `Bearer ${token}` } : {}) },
    body: JSON.stringify({ query, variables }),
  });
  if (!res.ok) throw new ApiError(`HTTP ${res.status}`);
  return (await res.json()) as { data?: any; errors?: { message: string; extensions?: any }[] };
}

async function login(): Promise<string> {
  const r = await post("mutation { loginAsGuest { token { accessToken } } }", {}, null);
  const t = r.data?.loginAsGuest?.token?.accessToken;
  if (!t) throw new ApiError("Could not obtain an API token");
  localStorage.setItem(TOKEN_KEY, t);
  return t;
}

let token: string | null = localStorage.getItem(TOKEN_KEY);

export async function gql<T = any>(query: string, variables: Record<string, unknown> = {}): Promise<T> {
  if (!token) token = await login();
  let r = await post(query, variables, token);
  if (r.errors?.some((e) => e.extensions?.CAIDO?.code === "AUTHORIZATION")) {
    token = await login();
    ws?.dispose();
    ws = null;
    r = await post(query, variables, token);
  }
  if (r.errors?.length) throw new ApiError(r.errors[0].message, r.errors[0].extensions?.CAIDO?.code);
  return r.data as T;
}

let ws: Client | null = null;

function wsClient(): Client {
  if (!ws) {
    const url = new URL("ws/graphql", location.href);
    url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
    ws = createClient({
      url: url.toString(),
      connectionParams: async () => {
        if (!token) token = await login();
        return { Authorization: `Bearer ${token}` };
      },
      retryAttempts: Infinity,
      shouldRetry: () => true,
    });
  }
  return ws;
}

/** Subscribe; returns an unsubscribe function. */
export function subscribe<T = any>(query: string, variables: Record<string, unknown>, onData: (d: T) => void): () => void {
  return wsClient().subscribe<T>(
    { query, variables },
    {
      next: (v) => v.data && onData(v.data as T),
      error: (e) => console.warn("subscription error", e),
      complete: () => {},
    },
  );
}

export function decodeBlob(b64: string | null | undefined): string {
  if (!b64) return "";
  const bin = atob(b64);
  const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
  return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
}
