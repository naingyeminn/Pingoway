import { useEffect, useState } from "react";
import { ApiError, api, getSession, loginUrl, logout, setToken } from "./api";
import { describeError, readLoginError } from "./errors";
import { Brand, ThemeToggle } from "./branding";
import type { AdminGroup, AdminUser, SessionInfo } from "./types";

type Notice = { kind: "idle" | "ok" | "error"; text: string };

const MANAGED_GROUPS = ["pending", "developers", "publishers", "admins"];

export default function AdminApp() {
  const [authState, setAuthState] = useState<"loading" | "anonymous" | "session" | "disabled">(
    "loading",
  );
  const [session, setSession] = useState<SessionInfo | null>(null);
  const [users, setUsers] = useState<AdminUser[]>([]);
  const [groups, setGroups] = useState<AdminGroup[]>([]);
  const [defaultLimit, setDefaultLimit] = useState(5);
  const [search, setSearch] = useState("");
  const [offset, setOffset] = useState(0);
  const [total, setTotal] = useState(0);
  const [pageSize, setPageSize] = useState(0);
  const [nextOffset, setNextOffset] = useState<number | null>(null);
  const [selectedId, setSelectedId] = useState("");
  const [groupDraft, setGroupDraft] = useState("");
  const [quotaDraft, setQuotaDraft] = useState("");
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const [loginError] = useState(readLoginError);

  const selected = users.find((user) => user.id === selectedId) ?? null;
  const isAdmin = session?.roles.includes("admin") ?? false;

  useEffect(() => {
    (async () => {
      try {
        const result = await getSession("publisher");
        if (result.state === "session") {
          setSession(result.session);
          setAuthState("session");
        } else if (result.state === "disabled") {
          setAuthState("disabled");
        } else {
          setAuthState("anonymous");
        }
      } catch (err) {
        setNotice({ kind: "error", text: describeError(err) });
        setAuthState("anonymous");
      }
    })();
  }, []);

  async function refresh(query = search, nextOffset = offset) {
    if (!isAdmin) return;
    try {
      const result = await api.adminUsers(query, nextOffset, 50);
      setUsers(result.items);
      setGroups(result.groups);
      setDefaultLimit(result.defaultConsumerLimit);
      setOffset(result.offset);
      setTotal(result.total);
      setPageSize(result.pageSize);
      setNextOffset(result.nextOffset ?? null);
      setSelectedId((current) =>
        result.items.some((user) => user.id === current)
          ? current
          : result.items[0]?.id || "",
      );
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        // The Keycloak session expired. Return to the login screen instead of
        // repeating the same error on every poll.
        setSession(null);
        setAuthState("anonymous");
        setToken("");
        return;
      }
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  useEffect(() => {
    if (!isAdmin) return;
    const timer = window.setTimeout(() => {
      void refresh(search, 0);
    }, 250);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isAdmin, search]);

  useEffect(() => {
    if (!selected) {
      setGroupDraft("");
      setQuotaDraft("");
      return;
    }
    setGroupDraft(selected.primaryGroup ?? "");
    setQuotaDraft(
      selected.consumerLimit === null || selected.consumerLimit === undefined
        ? ""
        : String(selected.consumerLimit),
    );
  }, [selected]);

  async function update(
    input: {
      group?: string;
      consumerLimit?: number;
      clearConsumerLimit?: boolean;
      enabled?: boolean;
    },
    message: string,
  ) {
    if (!selected) return;
    setBusy(true);
    try {
      await api.adminUpdateUser(selected.id, input);
      setNotice({ kind: "ok", text: message });
      await refresh(search, offset);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function saveGroup() {
    if (!selected) return;
    if (!groupDraft) {
      await update(
        { group: "" },
        `Removed ${selected.username} from the managed groups. They must sign in again for the change to take effect.`,
      );
      return;
    }
    await update(
      { group: groupDraft },
      `Moved ${selected?.username} to /${groupDraft}. They must click Refresh permissions or sign in again for the role to take effect.`,
    );
  }

  async function saveQuota(clear = false) {
    if (!clear && quotaDraft.trim() === "") {
      setNotice({ kind: "error", text: "Enter a limit, or use default." });
      return;
    }
    const limit = Number(quotaDraft);
    if (!clear && (!Number.isInteger(limit) || limit < 0)) {
      setNotice({ kind: "error", text: "Limit must be a whole number, 0 or greater." });
      return;
    }
    await update(
      clear ? { clearConsumerLimit: true } : { consumerLimit: limit },
      clear
        ? "Consumer limit reset to the default."
        : `Consumer limit set to ${limit === 0 ? "disabled" : limit}.`,
    );
  }

  async function toggleEnabled() {
    if (!selected) return;
    await update(
      { enabled: !selected.enabled },
      selected.enabled
        ? `${selected.username} disabled.`
        : `${selected.username} enabled.`,
    );
  }

  async function signOut() {
    // Token mode has no server session; clear the local token either way.
    setToken("");
    try {
      const { logoutUrl } = await logout("publisher");
      if (logoutUrl) {
        window.location.assign(logoutUrl);
        return;
      }
    } catch {
      // Local reload below.
    }
    window.location.reload();
  }

  if (authState === "loading") {
    return <div className="login-screen muted">Loading…</div>;
  }

  if (authState === "disabled") {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="admin" />
          <ThemeToggle />
          <p className="muted">
            The admin console needs browser login to be configured on the
            control plane.
          </p>
          <a className="link" href="/">
            Publisher console
          </a>
        </div>
      </div>
    );
  }

  if (!session) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="admin" />
          <ThemeToggle />
          <p className="muted">
            Sign in as an administrator to manage users, groups, and consumer
            limits.
          </p>
          {loginError && <div className="notice error">{loginError}</div>}
          <a className="button primary" href={loginUrl("publisher", "/admin")}>
            Sign in with Keycloak
          </a>
          <a className="link" href="/">
            Publisher console
          </a>
        </div>
      </div>
    );
  }

  if (!isAdmin) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="admin" />
          <ThemeToggle />
          <p className="muted">
            {session.name} does not have the <code>admin</code> role.
          </p>
          <a className="button primary" href="/">
            Publisher console
          </a>
          <button className="link" onClick={signOut}>
            Sign out
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="app">
      <header className="topbar">
        <div className="brand-group">
          <Brand section="admin" />
          <a className="link" href="/">
            Publisher console
          </a>
          <a className="link" href="/developer">
            Developer console
          </a>
        </div>
        <div className="meta">
          <span className="pill">
            {session.name} · {session.roles.join(", ")}
          </span>
          <ThemeToggle />
          <button className="link" onClick={signOut}>
            Sign out
          </button>
        </div>
      </header>

      <main className="developer-layout">
        <aside className="sidebar">
          <h2>
            Users
            <span className="quota-pill">{users.length}</span>
          </h2>
          <input
            value={search}
            placeholder="search username or email"
            onChange={(event) => setSearch(event.target.value)}
          />
          <ul className="gateway-list admin-user-list">
            {users.map((user) => (
              <li
                key={user.id}
                className={user.id === selectedId ? "active" : ""}
                onClick={() => setSelectedId(user.id)}
              >
                <span className="name">
                  {user.username}
                  {user.consumerLimitEffective > 0 &&
                    user.consumersUsed > user.consumerLimitEffective && (
                      <span className="badge">over limit</span>
                    )}
                </span>
                <span
                  className={`phase ${
                    user.enabled
                      ? user.primaryGroup === "pending"
                        ? "phase-pending"
                        : "phase-ready"
                      : "phase-invalid"
                  }`}
                >
                  {user.enabled ? user.primaryGroup || "no group" : "disabled"}
                </span>
                <span className="hash">{user.email || user.id}</span>
              </li>
            ))}
          </ul>
          {users.length === 0 && <p className="muted small">No matching users.</p>}
          <div className="admin-pager">
            <button
              className="link"
              disabled={offset === 0}
              onClick={() => void refresh(search, Math.max(0, offset - 50))}
            >
              Previous
            </button>
            <span className="muted small">
              {total === 0 ? "0" : `${offset + 1}–${offset + pageSize}`} of {total}
            </span>
            <button
              className="link"
              disabled={nextOffset === null}
              onClick={() => {
                if (nextOffset !== null) void refresh(search, nextOffset);
              }}
            >
              Next
            </button>
          </div>
        </aside>

        <section className="developer-detail">
          <div className="developer-content">
            {notice.text && (
              <div className={`notice ${notice.kind}`}>{notice.text}</div>
            )}
            {!selected ? (
              <p className="muted">Select a user.</p>
            ) : (
              <>
                <h3>
                  {selected.firstName || selected.lastName
                    ? `${selected.firstName} ${selected.lastName}`.trim()
                    : selected.username}
                </h3>
                <p className="muted small wrap-anywhere">
                  {selected.email || "no email"} · <code>{selected.username}</code> · sub{" "}
                  <code>{selected.id}</code>
                </p>
                <p className="muted small wrap-anywhere">
                  Groups:{" "}
                  {selected.groups.length === 0
                    ? "none"
                    : selected.groups.map((group) => group.name).join(", ")}
                </p>

                <div className="card">
                  <h3>Role group</h3>
                  <p className="muted small">
                    Users can be in one managed group from this console. Moving
                    them removes them from the other managed groups.
                  </p>
                  <div className="actions">
                    <select
                      value={groupDraft}
                      onChange={(event) => setGroupDraft(event.target.value)}
                    >
                      <option value="">unassigned</option>
                      {groups
                        .filter((group) =>
                          MANAGED_GROUPS.includes(group.name),
                        )
                        .map((group) => (
                          <option key={group.id} value={group.name}>
                            {group.path}
                          </option>
                        ))}
                    </select>
                    <button onClick={saveGroup} disabled={busy}>
                      Save group
                    </button>
                  </div>
                  <p className="muted small">
                    Role changes require the user to click Refresh permissions or
                    sign in again.
                  </p>
                </div>

                <div className="card">
                  <h3>Consumer limit</h3>
                  {selected.consumerLimitEffective > 0 &&
                    selected.consumersUsed >
                      selected.consumerLimitEffective && (
                      <div className="notice error">
                        Over the current limit ({selected.consumersUsed} owned,{" "}
                        {selected.consumerLimitEffective} allowed). The user
                        cannot create more consumers until they delete one or
                        you raise the limit.
                      </div>
                    )}
                  <p className="muted small">
                    {selected.consumersUsed} owned ·{" "}
                    {selected.consumerLimitEffective === 0
                      ? "self-service disabled"
                      : `limit ${selected.consumerLimitEffective}`}
                    {selected.consumerLimit !== null &&
                    selected.consumerLimit !== undefined ? (
                      <> · custom override</>
                    ) : (
                      <> · using default {defaultLimit}</>
                    )}
                  </p>
                  <div className="actions">
                    <input
                      type="number"
                      min={0}
                      value={quotaDraft}
                      placeholder={`default ${defaultLimit}`}
                      onChange={(event) => setQuotaDraft(event.target.value)}
                    />
                    <button onClick={() => saveQuota(false)} disabled={busy}>
                      Save limit
                    </button>
                    <button className="link" onClick={() => saveQuota(true)} disabled={busy}>
                      Use default
                    </button>
                  </div>
                  <p className="muted small">0 disables self-service creation.</p>
                </div>

                <div className="card">
                  <h3>Account state</h3>
                  <p className="muted small">
                    Disabling an account blocks future logins but does not delete
                    owned consumers or credentials.
                  </p>
                  <button
                    className={selected.enabled ? "danger" : ""}
                    onClick={toggleEnabled}
                    disabled={busy}
                  >
                    {selected.enabled ? "Disable account" : "Enable account"}
                  </button>
                </div>

              </>
            )}
          </div>
        </section>
      </main>
    </div>
  );
}
