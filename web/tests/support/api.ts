import { vi } from "vitest";

/** A JSON `Response`; a `null` body sends no body at all (204-style). */
export const json = (status: number, body: unknown) =>
  new Response(body === null ? null : JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** The API's error envelope. */
export const err = (status: number, code: string, message = code) => json(status, { error: { code, message } });

export type Handler = (req: Request) => Response | Promise<Response>;

const asRequest = (input: Request | string | URL, init?: RequestInit) =>
  input instanceof Request ? input : new Request(new URL(String(input), "http://localhost"), init);

/** Stubs `fetch`, answering `METHOD /path` (as sent, else percent-decoded) from `routes` and 404 for the rest. */
export function mockFetch(routes: Record<string, Handler>) {
  const fn = vi.fn(async (input: Request | string | URL, init?: RequestInit) => {
    const req = asRequest(input, init);
    const { pathname } = new URL(req.url);
    const h = routes[`${req.method} ${pathname}`] ?? routes[`${req.method} ${decodeURIComponent(pathname)}`];
    return h ? h(req) : err(404, "not_found", "nf");
  });
  vi.stubGlobal("fetch", fn);
  return fn;
}

export type Call = { method: string; path: string; search: string; body: unknown };

/** `mockFetch` that also returns every call, in order, with its parsed JSON body (`undefined` without one). */
export function mockFetchRecording(routes: Record<string, Handler>): Call[] {
  const calls: Call[] = [];
  const answer = mockFetch(routes);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL, init?: RequestInit) => {
      const req = asRequest(input, init);
      const url = new URL(req.url);
      const text = await req.clone().text();
      let body: unknown;
      try {
        body = text ? JSON.parse(text) : undefined;
      } catch {
        body = undefined;
      }
      calls.push({ method: req.method, path: url.pathname, search: url.search, body });
      return answer(req);
    }),
  );
  return calls;
}
