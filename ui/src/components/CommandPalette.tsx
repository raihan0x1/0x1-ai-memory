import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { IconSearch } from './Icons';

export interface CommandAction {
  id: string;
  label: string;
  hint: string;
  keywords?: string;
  run: () => void;
}

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  actions: CommandAction[];
}

/**
 * 0ms Command Palette (`Cmd+K` / `Ctrl+K`) using native top-layer `<dialog>`.
 */
export function CommandPalette({ open, onClose, actions }: CommandPaletteProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return actions;
    return actions.filter((a) =>
      `${a.label} ${a.hint} ${a.keywords ?? ''}`.toLowerCase().includes(q),
    );
  }, [actions, query]);

  useEffect(() => {
    const dlg = dialogRef.current;
    if (!dlg) return;
    if (open && !dlg.open) {
      setQuery('');
      setActiveIndex(0);
      dlg.showModal();
      window.requestAnimationFrame(() => inputRef.current?.focus());
    } else if (!open && dlg.open) {
      dlg.close();
    }
  }, [open]);

  useEffect(() => {
    const dlg = dialogRef.current;
    if (!dlg) return;
    const handleClose = () => {
      dlg.returnValue = '';
      onCloseRef.current();
    };
    dlg.addEventListener('close', handleClose);

    let cleanupFallback = () => {};
    if (!('closedBy' in HTMLDialogElement.prototype)) {
      const outside = (e: PointerEvent) => {
        const r = dlg.getBoundingClientRect();
        return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
      };
      let pressedOutside = false;
      const onDown = (e: PointerEvent) => {
        pressedOutside = outside(e);
      };
      const onUp = (e: PointerEvent) => {
        if (pressedOutside && outside(e)) dlg.close();
      };
      dlg.addEventListener('pointerdown', onDown);
      dlg.addEventListener('pointerup', onUp);
      cleanupFallback = () => {
        dlg.removeEventListener('pointerdown', onDown);
        dlg.removeEventListener('pointerup', onUp);
      };
    }

    return () => {
      dlg.removeEventListener('close', handleClose);
      cleanupFallback();
    };
  }, []);

  function runAction(action: CommandAction) {
    onClose();
    action.run();
  }

  function handleKeyDown(e: KeyboardEvent<HTMLDialogElement>) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (filtered.length > 0) setActiveIndex((i) => (i + 1) % filtered.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (filtered.length > 0) setActiveIndex((i) => (i - 1 + filtered.length) % filtered.length);
    } else if (e.key === 'Enter' && filtered[activeIndex]) {
      e.preventDefault();
      runAction(filtered[activeIndex]);
    }
  }

  return (
    <dialog
      ref={dialogRef}
      className="cmd-dialog"
      aria-label="Command palette"
      onKeyDown={handleKeyDown}
      {...({ closedby: 'any' } as Record<string, string>)}
    >
      <div className="cmd-input-row">
        <IconSearch size={15} />
        <input
          ref={inputRef}
          type="search"
          className="cmd-input"
          placeholder="Jump to route or run action…"
          aria-label="Filter commands"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setActiveIndex(0);
          }}
        />
        <span className="kbd" aria-hidden="true">
          ESC
        </span>
      </div>
      <ul className="cmd-list" aria-label="Available commands">
        {filtered.length === 0 ? (
          <li className="field-hint" style={{ padding: '12px 10px' }}>
            No matching commands.
          </li>
        ) : (
          filtered.map((item, idx) => (
            <li key={item.id}>
              <button
                type="button"
                className="cmd-item-btn"
                data-active={idx === activeIndex ? 'true' : 'false'}
                onMouseEnter={() => setActiveIndex(idx)}
                onClick={() => runAction(item)}
              >
                <span>{item.label}</span>
                <span className="kbd" aria-hidden="true">
                  {item.hint}
                </span>
              </button>
            </li>
          ))
        )}
      </ul>
    </dialog>
  );
}
