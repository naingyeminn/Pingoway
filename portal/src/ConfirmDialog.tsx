import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";

type Tone = "default" | "danger";

type BaseOptions = {
  title: string;
  description?: ReactNode;
  details?: ReactNode;
  confirmLabel?: string;
  cancelLabel?: string;
  tone?: Tone;
};

export type ConfirmOptions = BaseOptions & {
  /** Require this exact text before the confirm button is enabled. */
  requireText?: string;
  requireTextLabel?: string;
  /** Optional text input shown with the confirmation. */
  inputLabel?: string;
  inputPlaceholder?: string;
  inputInitialValue?: string;
  inputRequired?: boolean;
  multiline?: boolean;
};

export type AskOptions = BaseOptions & {
  inputLabel?: string;
  inputPlaceholder?: string;
  inputInitialValue?: string;
  inputRequired?: boolean;
  multiline?: boolean;
};

type ConfirmRequest = {
  kind: "confirm";
  options: ConfirmOptions;
  resolve: (value: boolean) => void;
};

type AskRequest = {
  kind: "ask";
  options: AskOptions;
  resolve: (value: string | null) => void;
};

type DialogRequest = ConfirmRequest | AskRequest;

type ConfirmContextValue = {
  confirm: (options: ConfirmOptions) => Promise<boolean>;
  ask: (options: AskOptions) => Promise<string | null>;
};

const ConfirmContext = createContext<ConfirmContextValue | null>(null);

export function useConfirm(): ConfirmContextValue {
  const context = useContext(ConfirmContext);
  if (!context) {
    throw new Error("useConfirm must be used inside ConfirmProvider");
  }
  return context;
}

export function ConfirmProvider({ children }: { children: ReactNode }) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const confirmRef = useRef<HTMLButtonElement>(null);
  const activeRef = useRef<DialogRequest | null>(null);
  const queueRef = useRef<DialogRequest[]>([]);
  const [request, setRequest] = useState<DialogRequest | null>(null);
  const [value, setValue] = useState("");

  const finish = useCallback((result: boolean | string | null) => {
    const active = activeRef.current;
    if (!active) return;

    activeRef.current = null;
    if (active.kind === "confirm") {
      active.resolve(result === true);
    } else {
      active.resolve(typeof result === "string" ? result : null);
    }

    const next = queueRef.current.shift() ?? null;
    if (next) {
      activeRef.current = next;
      setRequest(next);
    } else {
      setRequest(null);
    }
  }, []);

  const enqueue = useCallback((next: DialogRequest) => {
    if (activeRef.current) {
      queueRef.current.push(next);
      return;
    }
    activeRef.current = next;
    setRequest(next);
  }, []);

  const confirm = useCallback(
    (options: ConfirmOptions) =>
      new Promise<boolean>((resolve) => {
        enqueue({ kind: "confirm", options, resolve });
      }),
    [enqueue],
  );

  const ask = useCallback(
    (options: AskOptions) =>
      new Promise<string | null>((resolve) => {
        enqueue({ kind: "ask", options, resolve });
      }),
    [enqueue],
  );

  useEffect(() => {
    if (!request) return;
    setValue(request.options.inputInitialValue ?? "");
  }, [request]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (request && !dialog.open) {
      dialog.showModal();
    } else if (!request && dialog.open) {
      dialog.close();
    }
  }, [request]);

  useEffect(() => {
    if (!request) return;
    const options = request.options;
    const requireText =
      request.kind === "confirm" ? request.options.requireText : undefined;
    const hasInput =
      request.kind === "ask" ||
      requireText !== undefined ||
      options.inputLabel !== undefined;
    const multilineInput = options.multiline ?? request.kind === "ask";
    const timer = window.setTimeout(() => {
      if (hasInput) {
        (multilineInput ? textareaRef.current : inputRef.current)?.focus();
      } else if (options.tone === "danger") {
        cancelRef.current?.focus();
      } else {
        confirmRef.current?.focus();
      }
    }, 0);
    return () => window.clearTimeout(timer);
  }, [request]);

  useEffect(() => {
    if (!request) return;
    const previous = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      document.body.style.overflow = previous;
    };
  }, [request]);

  const options = request?.options;
  const tone = options?.tone ?? "default";
  const isAsk = request?.kind === "ask";
  const requireText =
    request?.kind === "confirm" ? request.options.requireText : undefined;
  const requireTextLabel =
    request?.kind === "confirm" ? request.options.requireTextLabel : undefined;
  const hasInput =
    !!request &&
    (isAsk || requireText !== undefined || options?.inputLabel !== undefined);
  const inputRequired = options?.inputRequired ?? false;
  const multiline = options?.multiline ?? isAsk;
  const canSubmit =
    requireText !== undefined
      ? value === requireText
      : !inputRequired || value.trim().length > 0;
  const contextValue = useMemo(() => ({ confirm, ask }), [confirm, ask]);

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!request || !canSubmit) return;
    finish(isAsk ? value.trim() : true);
  }

  return (
    <ConfirmContext.Provider value={contextValue}>
      {children}
      <dialog
        ref={dialogRef}
        className={`confirm-dialog${tone === "danger" ? " danger" : ""}`}
        role={tone === "danger" ? "alertdialog" : "dialog"}
        aria-modal="true"
        aria-labelledby="confirm-title"
        aria-describedby={options?.description ? "confirm-description" : undefined}
        onCancel={(event) => {
          event.preventDefault();
          finish(null);
        }}
        onClose={() => {
          if (activeRef.current) finish(null);
        }}
        onMouseDown={(event) => {
          if (event.target !== event.currentTarget) return;
          if (tone === "danger") return;
          finish(null);
        }}
      >
        {request && options && (
          <form className="confirm-form" onSubmit={submit}>
            <div className="confirm-head">
              <span
                className={`confirm-icon${tone === "danger" ? " danger" : ""}`}
                aria-hidden="true"
              >
                !
              </span>
              <div>
                <h2 id="confirm-title">{options.title}</h2>
                {options.description && (
                  <div id="confirm-description" className="confirm-description">
                    {options.description}
                  </div>
                )}
              </div>
            </div>

            {options.details && (
              <div className="confirm-details">{options.details}</div>
            )}

            {hasInput && (
              <label className="field confirm-field">
                <span>
                  {options.inputLabel ?? requireTextLabel ?? "Value"}
                </span>
                {multiline ? (
                  <textarea
                    ref={textareaRef}
                    rows={3}
                    value={value}
                    placeholder={options.inputPlaceholder}
                    onChange={(event) => setValue(event.target.value)}
                  />
                ) : (
                  <input
                    ref={inputRef}
                    value={value}
                    placeholder={options.inputPlaceholder ?? requireText}
                    autoComplete="off"
                    spellCheck={false}
                    onChange={(event) => setValue(event.target.value)}
                  />
                )}
                {requireText !== undefined && value !== requireText && (
                  <span className="muted small">
                    Type{" "}
                    <code>{requireText}</code> exactly to enable this action.
                  </span>
                )}
                {requireText === undefined && inputRequired && !value.trim() && (
                  <span className="muted small">This field is required.</span>
                )}
              </label>
            )}

            <div className="confirm-actions">
              <button
                ref={cancelRef}
                type="button"
                onClick={() => finish(null)}
              >
                {options.cancelLabel ?? "Cancel"}
              </button>
              <button
                ref={confirmRef}
                type="submit"
                className={tone === "danger" ? "danger" : "primary"}
                disabled={!canSubmit}
              >
                {options.confirmLabel ??
                  (isAsk ? "Continue" : "Confirm")}
              </button>
            </div>
          </form>
        )}
      </dialog>
    </ConfirmContext.Provider>
  );
}
