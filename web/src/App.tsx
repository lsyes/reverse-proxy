import { useEffect, useState } from "react";
import { ApiError, api, getToken, setToken } from "./api";
import { CommandPalette } from "./components/CommandPalette";
import { Shell } from "./components/Shell";
import { pageById, pageFromHash, type PageId } from "./navigation";
import Accounts from "./pages/Accounts";
import Dashboard from "./pages/Dashboard";
import Keys from "./pages/Keys";
import Logs from "./pages/Logs";
import Models from "./pages/Models";
import Playground from "./pages/Playground";
import SettingsPage from "./pages/Settings";
import { Login } from "./pages/Login";
import type { Info, Settings } from "./types";

function currentPage(): PageId {
  return pageFromHash(window.location.hash);
}

export default function App() {
  const [token, setTokenState] = useState(getToken());
  const [info, setInfo] = useState<Info | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [page, setPage] = useState<PageId>(currentPage);
  const [booting, setBooting] = useState(Boolean(getToken()));
  const [bootError, setBootError] = useState("");
  const [sessionNotice, setSessionNotice] = useState("");
  const [bootAttempt, setBootAttempt] = useState(0);
  const [mobileOpen, setMobileOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);

  useEffect(() => {
    const onHashChange = () => {
      setPage(currentPage());
      setMobileOpen(false);
    };
    window.addEventListener("hashchange", onHashChange);
    if (!window.location.hash) {
      window.history.replaceState(null, "", "#/dashboard");
    }
    return () => window.removeEventListener("hashchange", onHashChange);
  }, []);

  useEffect(() => {
    const onUnauthorized = () => {
      setToken("");
      setTokenState("");
      setInfo(null);
      setSettings(null);
      setSessionNotice("管理令牌已失效，请重新登录。");
    };
    window.addEventListener("wb-unauthorized", onUnauthorized);
    return () => window.removeEventListener("wb-unauthorized", onUnauthorized);
  }, []);

  useEffect(() => {
    if (!token) {
      setInfo(null);
      setSettings(null);
      setBooting(false);
      return;
    }
    let alive = true;
    setBooting(true);
    setBootError("");
    Promise.all([
      api<Info>("/admin/api/info"),
      api<{ settings: Settings }>("/admin/api/settings"),
    ])
      .then(([nextInfo, nextSettings]) => {
        if (!alive) return;
        setInfo(nextInfo);
        setSettings(nextSettings.settings);
        setBooting(false);
      })
      .catch((cause) => {
        if (!alive) return;
        setBooting(false);
        if (cause instanceof ApiError && cause.status === 401) return;
        setBootError(
          cause instanceof ApiError
            ? cause.message
            : "无法连接到管理服务，请确认代理已启动后重试。"
        );
      });
    return () => {
      alive = false;
    };
  }, [token, bootAttempt]);

  useEffect(() => {
    document.title = `${pageById(page).label} · WorkBuddy Proxy`;
  }, [page]);

  useEffect(() => {
    if (!info) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setPaletteOpen((open) => !open);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [info]);

  const login = (nextToken: string) => {
    setSessionNotice("");
    setBootError("");
    setToken(nextToken);
    setTokenState(nextToken);
    setBootAttempt((attempt) => attempt + 1);
  };

  const logout = () => {
    setToken("");
    setTokenState("");
    setInfo(null);
    setSettings(null);
    setSessionNotice("");
    setPaletteOpen(false);
    setMobileOpen(false);
  };

  const goTo = (next: PageId) => {
    setPaletteOpen(false);
    if (next === page) return;
    window.location.hash = `#/${next}`;
  };

  if (!token) {
    return <Login onLogin={login} initialError={sessionNotice || undefined} />;
  }

  if (booting) {
    return (
      <div className="boot-screen">
        <div className="boot-mark">
          <span>W</span>
          <i />
        </div>
        <div className="boot-copy">
          <strong>WorkBuddy Proxy</strong>
          <span>正在连接管理服务…</span>
        </div>
        <div className="boot-track">
          <span />
        </div>
      </div>
    );
  }

  if (!info) {
    return (
      <Login
        onLogin={login}
        initialError={bootError || sessionNotice || "管理服务暂时不可用，请稍后重试。"}
      />
    );
  }

  return (
    <>
      <Shell
        page={page}
        info={info}
        settings={settings}
        mobileOpen={mobileOpen}
        onMobileOpen={() => setMobileOpen(true)}
        onMobileClose={() => setMobileOpen(false)}
        onOpenPalette={() => setPaletteOpen(true)}
        onLogout={logout}
      >
        {page === "dashboard" ? <Dashboard info={info} /> : null}
        {page === "accounts" ? <Accounts /> : null}
        {page === "models" ? <Models /> : null}
        {page === "keys" ? <Keys /> : null}
        {page === "playground" ? <Playground /> : null}
        {page === "logs" ? <Logs /> : null}
        {page === "settings" ? (
          <SettingsPage
            info={info}
            initialSettings={settings}
            onSaved={(next) => setSettings(next)}
          />
        ) : null}
      </Shell>
      <CommandPalette
        open={paletteOpen}
        current={page}
        onClose={() => setPaletteOpen(false)}
        onSelect={goTo}
      />
    </>
  );
}
