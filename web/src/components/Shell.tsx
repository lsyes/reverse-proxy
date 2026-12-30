import { useEffect, useRef, type ReactNode } from "react";
import { Icon } from "./Icon";
import { IconButton } from "./ui";
import { NAV_GROUPS, pageById, strategyLabel, type PageId } from "../navigation";
import type { Info, Settings } from "../types";

const SHORTCUT = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘ K" : "Ctrl K";

function SidebarContent({
  page,
  info,
  settings,
  onLogout,
  onNavigate,
  mobile = false,
}: {
  page: PageId;
  info: Info;
  settings: Settings | null;
  onLogout: () => void;
  onNavigate: () => void;
  mobile?: boolean;
}) {
  return (
    <div className="sidebar-inner">
      <div className="brand-row">
        <a className="brand" href="#/dashboard" onClick={onNavigate} aria-label="WorkBuddy Proxy 首页">
          <span className="brand-mark" aria-hidden="true">
            <span>W</span>
            <i />
          </span>
          <span className="brand-copy">
            <strong>WorkBuddy</strong>
            <small>Proxy Console</small>
          </span>
        </a>
        {mobile ? (
          <IconButton icon="close" label="关闭导航" onClick={onNavigate} className="mobile-close" />
        ) : null}
      </div>

      <nav className="side-nav" aria-label="主导航">
        {NAV_GROUPS.map((group) => (
          <div className="nav-group" key={group.label}>
            <span className="nav-group-label">{group.label}</span>
            {group.items.map((id) => {
              const item = pageById(id);
              return (
                <a
                  key={id}
                  href={`#/${id}`}
                  className={`nav-link ${page === id ? "is-active" : ""}`}
                  aria-current={page === id ? "page" : undefined}
                  onClick={onNavigate}
                >
                  <span className="nav-icon">
                    <Icon name={item.icon} size={18} />
                  </span>
                  <span className="nav-label">{item.label}</span>
                  {page === id ? <span className="nav-active-mark" aria-hidden="true" /> : null}
                </a>
              );
            })}
          </div>
        ))}
      </nav>

      <div className="sidebar-foot">
        <div className="side-status">
          <div className="side-status-head">
            <span className="status-dot is-online" />
            <span>服务在线</span>
            <span className="side-version">v{info.version}</span>
          </div>
          <div className="side-meta">
            <span>监听</span>
            <code title={info.bind}>{info.bind}</code>
          </div>
          <div className="side-meta">
            <span>调度</span>
            <span className="side-meta-value">
              {settings ? strategyLabel(settings.rotation_strategy) : "已连接"}
            </span>
          </div>
        </div>
        <button type="button" className="side-logout" onClick={onLogout}>
          <Icon name="logout" size={16} />
          <span>退出管理</span>
        </button>
      </div>
    </div>
  );
}

export function Shell({
  page,
  info,
  settings,
  mobileOpen,
  onMobileOpen,
  onMobileClose,
  onOpenPalette,
  onLogout,
  children,
}: {
  page: PageId;
  info: Info;
  settings: Settings | null;
  mobileOpen: boolean;
  onMobileOpen: () => void;
  onMobileClose: () => void;
  onOpenPalette: () => void;
  onLogout: () => void;
  children: ReactNode;
}) {
  const current = pageById(page);
  const closeRef = useRef(onMobileClose);
  closeRef.current = onMobileClose;

  useEffect(() => {
    if (!mobileOpen) return;
    const previous = document.activeElement as HTMLElement | null;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const focusTimer = window.setTimeout(() => {
      const aside = document.querySelector<HTMLElement>(".sidebar-mobile.is-open");
      aside?.querySelector<HTMLElement>(".mobile-close")?.focus();
    }, 80);
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        closeRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const aside = document.querySelector<HTMLElement>(".sidebar-mobile.is-open");
      if (!aside) return;
      const items = Array.from(
        aside.querySelectorAll<HTMLElement>(
          'a[href], button:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])'
        )
      ).filter((element) => element.offsetParent !== null);
      if (items.length === 0) return;
      const first = items[0];
      const last = items[items.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      window.clearTimeout(focusTimer);
      document.body.style.overflow = previousOverflow;
      document.removeEventListener("keydown", onKey);
      previous?.focus?.();
    };
  }, [mobileOpen]);

  return (
    <div className="app-shell">
      <a className="skip-link" href="#main-content">
        跳到主要内容
      </a>

      <aside className="sidebar sidebar-desktop">
        <SidebarContent
          page={page}
          info={info}
          settings={settings}
          onLogout={onLogout}
          onNavigate={() => undefined}
        />
      </aside>

      <div
        className={`sidebar-scrim ${mobileOpen ? "is-visible" : ""}`}
        onClick={onMobileClose}
        aria-hidden="true"
      />
      <aside
        className={`sidebar sidebar-mobile ${mobileOpen ? "is-open" : ""}`}
        aria-label="移动端导航"
        aria-hidden={!mobileOpen}
      >
        <SidebarContent
          page={page}
          info={info}
          settings={settings}
          onLogout={onLogout}
          onNavigate={onMobileClose}
          mobile
        />
      </aside>

      <div className="app-main">
        <header className="topbar">
          <div className="topbar-left">
            <IconButton
              icon="menu"
              label="打开导航"
              className="menu-button"
              onClick={onMobileOpen}
            />
            <div className="crumbs">
              <span className="crumb-root">WorkBuddy</span>
              <Icon name="chevronRight" size={14} />
              <span className="crumb-current">{current.label}</span>
            </div>
          </div>
          <div className="topbar-right">
            <button
              type="button"
              className="command-trigger"
              aria-label="快速跳转"
              title="快速跳转"
              onClick={onOpenPalette}
            >
              <Icon name="search" size={16} />
              <span>快速跳转</span>
              <kbd>{SHORTCUT}</kbd>
            </button>
            <span className="topbar-endpoint" title={`监听地址 ${info.bind}`}>
              <Icon name="server" size={15} />
              <code>{info.bind}</code>
            </span>
            <span className="topbar-live">
              <span className="status-dot is-online" />
              在线
            </span>
          </div>
        </header>

        <main className="content" id="main-content">
          <div className="page" key={page}>
            {children}
          </div>
        </main>
      </div>
    </div>
  );
}
