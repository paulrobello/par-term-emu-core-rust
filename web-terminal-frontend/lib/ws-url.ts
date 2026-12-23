/** Page query parameters the server reads from the WebSocket URL. */
const FORWARDED_PARAMS = ['session', 'preset', 'readonly', 'api_key'] as const;

/** `baseUrl` with the page's connection parameters (`search`) appended. */
export function withPageParams(baseUrl: string, search: string): string {
  const page = new URLSearchParams(search);
  const query = FORWARDED_PARAMS.flatMap((name) => {
    const value = page.get(name);
    return value ? [`${name}=${encodeURIComponent(value)}`] : [];
  }).join('&');
  if (!query) return baseUrl;
  return `${baseUrl}${baseUrl.includes('?') ? '&' : '?'}${query}`;
}

/**
 * `url` without its `api_key` parameters, and the last key's value as written
 * (still percent-encoded), or null when it carried none.
 */
export function splitApiKey(url: string): { url: string; apiKey: string | null } {
  const start = url.indexOf('?');
  if (start < 0) return { url, apiKey: null };
  let apiKey: string | null = null;
  const kept = url.slice(start + 1).split('&').filter((pair) => {
    const eq = pair.indexOf('=');
    const name = eq < 0 ? pair : pair.slice(0, eq);
    if (name.replace(/%5f/gi, '_') !== 'api_key') return true;
    apiKey = eq < 0 ? '' : pair.slice(eq + 1);
    return false;
  });
  const query = kept.join('&');
  return { url: `${url.slice(0, start)}${query && `?${query}`}`, apiKey };
}

/** `url` with `apiKey` (percent-encoded already) added for dialing. */
export function withApiKey(url: string, apiKey: string | undefined): string {
  if (!apiKey) return url;
  return `${url}${url.includes('?') ? '&' : '?'}api_key=${apiKey}`;
}

/** The server a key belongs to: scheme and host, or `url` when it has none. */
export function serverOf(url: string): string {
  try {
    const { protocol, host } = new URL(url);
    return `${protocol}//${host}`;
  } catch {
    return url;
  }
}
