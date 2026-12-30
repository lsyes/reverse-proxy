const HTML_HINT = /<(?:!doctype|html|head|body|title|h1|center)\b/i;
const REVOKED_HINT =
  /refresh token revoked|invalid_grant|\bcode\b\s*[:=]\s*"?12153"?/i;
const MAX_LENGTH = 260;

function decodeEntities(value: string) {
  return value
    .replace(/&#x([0-9a-f]+);/gi, (_, hex: string) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, decimal: string) => String.fromCodePoint(Number(decimal)))
    .replace(/&nbsp;/gi, " ")
    .replace(/&quot;/gi, '"')
    .replace(/&#39;|&apos;/gi, "'")
    .replace(/&lt;/gi, "<")
    .replace(/&gt;/gi, ">")
    .replace(/&amp;/gi, "&");
}

function stripMarkup(value: string) {
  return decodeEntities(
    value
      .replace(/<(script|style)[^>]*>[\s\S]*?<\/\1>/gi, " ")
      .replace(/<[^>]*>/g, " ")
  )
    .replace(/\s+/g, " ")
    .trim();
}

function truncate(value: string, length = MAX_LENGTH) {
  const chars = Array.from(value);
  return chars.length > length ? `${chars.slice(0, length - 1).join("")}…` : value;
}

function htmlTitle(raw: string) {
  const match =
    raw.match(/<title[^>]*>([\s\S]*?)<\/title>/i) ||
    raw.match(/<h1[^>]*>([\s\S]*?)<\/h1>/i);
  return match ? stripMarkup(match[1]) : "";
}

function extractStatus(raw: string, title: string) {
  const explicit = raw.match(/\bHTTP(?:\/[\d.]+)?\s+([45]\d\d)\b/i);
  if (explicit) return explicit[1];
  const fromTitle = title.match(/\b([45]\d\d)\b/);
  return fromTitle ? fromTitle[1] : "";
}

function parseEmbeddedJson(raw: string): Record<string, unknown> | null {
  for (let start = raw.indexOf("{"); start !== -1; start = raw.indexOf("{", start + 1)) {
    for (let end = raw.lastIndexOf("}"); end > start; end = raw.lastIndexOf("}", end - 1)) {
      try {
        const parsed = JSON.parse(raw.slice(start, end + 1));
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          const record = parsed as Record<string, unknown>;
          const nested = record.error;
          if (
            isRecord(nested) ||
            typeof nested === "string" ||
            typeof record.msg === "string" ||
            typeof record.message === "string"
          ) {
            return record;
          }
        }
      } catch {
        /* Keep looking for a valid JSON object embedded in the message. */
      }
    }
  }
  return null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function jsonErrorText(record: Record<string, unknown>) {
  const nested = isRecord(record.error) ? record.error : null;
  const candidates = [
    record.msg,
    record.message,
    nested?.msg,
    nested?.message,
    typeof record.error === "string" ? record.error : undefined,
  ];
  const message = candidates.find((value): value is string => typeof value === "string" && value.trim() !== "");
  return message ? message.trim() : "";
}

function statusMessage(status: string) {
  if (status === "401") {
    return "上游鉴权失败（HTTP 401），账号令牌可能已失效。请重新登录 WorkBuddy 桌面端后重新导入账号。";
  }
  if (status === "403") {
    return "上游拒绝访问（HTTP 403），当前账号可能没有权限或已被限制。";
  }
  if (status === "429") {
    return "上游限流（HTTP 429），请求过于频繁，请稍后重试。";
  }
  if (status.startsWith("5")) {
    return `上游服务暂时不可用（HTTP ${status}），请稍后重试。`;
  }
  return `上游拒绝了请求（HTTP ${status}）。`;
}

function knownMessage(source: string) {
  if (/no available account|no_available_account|no WorkBuddy account is currently available/i.test(source)) {
    return "当前没有可用账号，请检查账号池状态。";
  }
  if (/invalid api key/i.test(source)) {
    return "客户端密钥无效或已被删除。";
  }
  if (/invalid admin token|admin token required/i.test(source)) {
    return "管理令牌无效或已过期。";
  }
  if (/account not found/i.test(source)) {
    return "账号不存在或已被删除。";
  }
  if (/key not found/i.test(source)) {
    return "密钥不存在或已被删除。";
  }
  return "";
}

/** Turn upstream HTML/JSON error payloads into concise, actionable messages. */
export function humanizeError(raw: string | null | undefined): string {
  const source = (raw || "").trim();
  if (!source) return "未知错误";

  if (REVOKED_HINT.test(source)) {
    return "WorkBuddy 刷新令牌已失效（refresh token revoked）。请重新登录桌面端后重新导入账号。";
  }

  const known = knownMessage(source);
  if (known) return known;

  const title = HTML_HINT.test(source) ? htmlTitle(source) : "";
  const status = extractStatus(source, title);
  const json = parseEmbeddedJson(source);

  if (json) {
    const message = jsonErrorText(json);
    if (message) {
      if (REVOKED_HINT.test(message)) {
        return "WorkBuddy 刷新令牌已失效（refresh token revoked）。请重新登录桌面端后重新导入账号。";
      }
      const cleaned = truncate(stripMarkup(message));
      if (cleaned) return cleaned;
    }
  }

  const cleaned = truncate(stripMarkup(source));
  if (!cleaned) return "未知错误";

  if (status) return statusMessage(status);
  return cleaned;
}

export function isRefreshTokenRevoked(raw: string | null | undefined): boolean {
  return REVOKED_HINT.test(raw || "");
}
