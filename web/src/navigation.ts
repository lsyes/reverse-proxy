import type { IconName } from "./components/Icon";
import type { Settings } from "./types";

export type PageId = "dashboard" | "accounts" | "models" | "keys" | "playground" | "logs" | "settings";

export interface PageDefinition {
  id: PageId;
  label: string;
  eyebrow: string;
  description: string;
  icon: IconName;
}

export const PAGES: PageDefinition[] = [
  {
    id: "dashboard",
    label: "运行概览",
    eyebrow: "Overview",
    description: "实时掌握网关流量、账号池健康与调用质量。",
    icon: "dashboard",
  },
  {
    id: "accounts",
    label: "账号池",
    eyebrow: "Account routing",
    description: "管理 WorkBuddy 账号，控制令牌刷新、积分与调度优先级。",
    icon: "accounts",
  },
  {
    id: "models",
    label: "模型目录",
    eyebrow: "Model catalog",
    description: "浏览上游可用模型及其上下文、输出与能力标记。",
    icon: "models",
  },
  {
    id: "keys",
    label: "接入密钥",
    eyebrow: "Client access",
    description: "为外部客户端签发密钥，并查看兼容协议的接入方式。",
    icon: "keys",
  },
  {
    id: "playground",
    label: "调试台",
    eyebrow: "Playground",
    description: "直接在控制台验证模型、账号池与流式输出。",
    icon: "playground",
  },
  {
    id: "logs",
    label: "调用日志",
    eyebrow: "Observability",
    description: "查看最近的请求表现，快速定位延迟、错误与账号切换。",
    icon: "logs",
  },
  {
    id: "settings",
    label: "系统设置",
    eyebrow: "System",
    description: "调整调度策略、故障冷却、自动化任务与访问控制。",
    icon: "settings",
  },
];

export const NAV_GROUPS: Array<{ label: string; items: PageId[] }> = [
  { label: "工作台", items: ["dashboard", "accounts"] },
  { label: "接入", items: ["models", "keys", "playground"] },
  { label: "运维", items: ["logs", "settings"] },
];

export function pageById(id: PageId): PageDefinition {
  return PAGES.find((page) => page.id === id) || PAGES[0];
}

export function pageFromHash(hash: string): PageId {
  const clean = hash.replace(/^#\/?/, "").split("?")[0].trim();
  const found = PAGES.find((page) => page.id === clean);
  return found ? found.id : "dashboard";
}

const STRATEGY_LABELS: Record<Settings["rotation_strategy"], string> = {
  round_robin: "轮询调度",
  least_recent: "最少使用",
  weighted: "加权随机",
};

export function strategyLabel(strategy: Settings["rotation_strategy"] | string): string {
  return STRATEGY_LABELS[strategy as Settings["rotation_strategy"]] || strategy;
}
