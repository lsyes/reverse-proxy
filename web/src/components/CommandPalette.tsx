import { useEffect, useMemo, useState } from "react";
import { PAGES, type PageId } from "../navigation";
import { Icon } from "./Icon";
import { Modal, SearchInput } from "./ui";

export function CommandPalette({
  open,
  current,
  onClose,
  onSelect,
}: {
  open: boolean;
  current: PageId;
  onClose: () => void;
  onSelect: (page: PageId) => void;
}) {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);

  useEffect(() => {
    if (open) {
      setQuery("");
      setActive(0);
    }
  }, [open]);

  const results = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return PAGES;
    return PAGES.filter((page) =>
      [page.label, page.eyebrow, page.description, page.id].some((value) =>
        value.toLowerCase().includes(needle)
      )
    );
  }, [query]);

  useEffect(() => {
    setActive((index) => Math.min(index, Math.max(0, results.length - 1)));
  }, [results.length]);

  const choose = (page: PageId) => {
    onSelect(page);
    onClose();
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      title="快速跳转"
      description="搜索页面名称、功能或路径"
      size="sm"
    >
      <div className="command-palette">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="输入页面名称或关键词…"
          label="搜索页面"
          autoFocus
          onKeyDown={(event) => {
            if (event.key === "ArrowDown") {
              event.preventDefault();
              setActive((index) => (index + 1) % Math.max(1, results.length));
            } else if (event.key === "ArrowUp") {
              event.preventDefault();
              setActive((index) => (index - 1 + Math.max(1, results.length)) % Math.max(1, results.length));
            } else if (event.key === "Enter" && results[active]) {
              event.preventDefault();
              choose(results[active].id);
            }
          }}
        />
        {results.length === 0 ? (
          <div className="command-empty">
            <Icon name="search" size={18} />
            没有匹配的页面
          </div>
        ) : (
          <div className="command-list" role="listbox" aria-label="页面列表">
            {results.map((page, index) => (
              <button
                type="button"
                role="option"
                aria-selected={index === active}
                key={page.id}
                className={`command-item ${index === active ? "is-active" : ""}`}
                onMouseEnter={() => setActive(index)}
                onClick={() => choose(page.id)}
              >
                <span className="command-icon">
                  <Icon name={page.icon} size={18} />
                </span>
                <span className="command-copy">
                  <span className="command-label">
                    {page.label}
                    {page.id === current ? <span className="command-current">当前</span> : null}
                  </span>
                  <span className="command-description">{page.description}</span>
                </span>
                <Icon name="arrowRight" size={16} />
              </button>
            ))}
          </div>
        )}
        <div className="command-hint">
          <span>
            <kbd>↑</kbd>
            <kbd>↓</kbd> 选择
          </span>
          <span>
            <kbd>Enter</kbd> 打开
          </span>
          <span>
            <kbd>Esc</kbd> 关闭
          </span>
        </div>
      </div>
    </Modal>
  );
}
