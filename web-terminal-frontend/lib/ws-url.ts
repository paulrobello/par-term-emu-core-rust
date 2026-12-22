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
