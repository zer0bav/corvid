export function bytes(n: number | null | undefined): string {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function time(ms: number | null | undefined): string {
  if (ms == null) return "";
  const d = new Date(ms);
  const pad = (x: number) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function statusClass(code: number | null | undefined): string {
  if (code == null) return "st-none";
  if (code >= 500) return "st-5";
  if (code >= 400) return "st-4";
  if (code >= 300) return "st-3";
  if (code >= 200) return "st-2";
  return "st-1";
}

export function curl(raw: string, isTls: boolean, host: string, port: number): string {
  const [head, ...rest] = raw.split("\r\n\r\n");
  const body = rest.join("\r\n\r\n");
  const lines = head.split("\r\n");
  const [method, target] = lines[0].split(" ");
  const scheme = isTls ? "https" : "http";
  const defPort = isTls ? 443 : 80;
  const url = `${scheme}://${host}${port === defPort ? "" : `:${port}`}${target}`;
  const q = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
  const parts = [`curl -X ${method} ${q(url)}`];
  for (const l of lines.slice(1)) {
    const i = l.indexOf(":");
    if (i < 0) continue;
    const name = l.slice(0, i).trim();
    if (/^(host|content-length)$/i.test(name)) continue;
    parts.push(`-H ${q(`${name}: ${l.slice(i + 1).trim()}`)}`);
  }
  if (body) parts.push(`--data-binary ${q(body)}`);
  return parts.join(" \\\n  ");
}
