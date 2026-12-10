"""Diviora licensing and configuration-distribution server.

* One licence ID = one device: the first activation binds a licence key to a device ID;
  other devices are refused until the developer resets the binding.
* Invite tokens (issued by the developer) create a time-limited licence on redemption.
* The developer publishes the master configuration (Equalizer APO text + watermark
  lines); activated clients poll for new versions and apply them automatically.
* Configurations are end-to-end encrypted by the developer app: the server receives the
  configuration sealed with a random content key, plus that key wrapped separately for each
  activated device's public key (sent at activation). The server cannot read configurations,
  and each device can only open what was wrapped for it. Stored blobs are additionally
  encrypted at rest (AES-256-GCM) and only served to valid sessions.

Environment (all required in production, see backend/README.md):
  DIVIORA_ADMIN_TOKEN   developer API token (long random string)
  DIVIORA_SECRET        base64 32 bytes: signs client session tokens
  DIVIORA_CONFIG_KEY    base64 32 bytes: encrypts stored configurations
  DIVIORA_DB            SQLite path (default: diviora.db)
Run behind HTTPS (e.g. a reverse proxy); never expose plain HTTP.
"""
import base64
import hashlib
import hmac
import json
import os
import secrets
import sqlite3
import time
from contextlib import contextmanager
from typing import Optional

from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from fastapi import Depends, FastAPI, Header, HTTPException
from pydantic import BaseModel, Field

SESSION_SECONDS = 7 * 24 * 3600


def _env_key(name: str) -> bytes:
    raw = os.environ.get(name)
    if not raw:
        raise RuntimeError(f"Environment variable {name} is required (base64 of 32 random bytes).")
    key = base64.b64decode(raw)
    if len(key) != 32:
        raise RuntimeError(f"{name} must decode to exactly 32 bytes.")
    return key


class Settings:
    def __init__(self):
        self.admin_token = os.environ.get("DIVIORA_ADMIN_TOKEN", "")
        if len(self.admin_token) < 24:
            raise RuntimeError("DIVIORA_ADMIN_TOKEN is required and must be at least 24 characters.")
        self.secret = _env_key("DIVIORA_SECRET")
        self.config_key = _env_key("DIVIORA_CONFIG_KEY")
        self.db_path = os.environ.get("DIVIORA_DB", "diviora.db")


def create_app(settings: Optional[Settings] = None) -> FastAPI:
    s = settings or Settings()
    app = FastAPI(title="Diviora licensing & config API", version="3.0.0")

    @contextmanager
    def db():
        conn = sqlite3.connect(s.db_path)
        conn.row_factory = sqlite3.Row
        try:
            yield conn
            conn.commit()
        finally:
            conn.close()

    with db() as c:
        c.executescript(
            """
            CREATE TABLE IF NOT EXISTS licenses (
                license_key TEXT PRIMARY KEY,
                device_id   TEXT,
                created_at  INTEGER NOT NULL,
                expires_at  INTEGER NOT NULL,
                revoked     INTEGER NOT NULL DEFAULT 0,
                note        TEXT
            );
            CREATE TABLE IF NOT EXISTS invites (
                token       TEXT PRIMARY KEY,
                days        INTEGER NOT NULL,
                created_at  INTEGER NOT NULL,
                redeemed_by TEXT
            );
            CREATE TABLE IF NOT EXISTS configs (
                version     INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at  INTEGER NOT NULL,
                sha256      TEXT NOT NULL,
                nonce       BLOB NOT NULL,
                ciphertext  BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS security_events (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                at          INTEGER NOT NULL,
                kind        TEXT NOT NULL,
                detail      TEXT NOT NULL,
                device      TEXT NOT NULL,
                license_key TEXT
            );
            CREATE TABLE IF NOT EXISTS config_keys (
                version     INTEGER NOT NULL,
                license_key TEXT NOT NULL,
                wrapped     TEXT NOT NULL,
                PRIMARY KEY (version, license_key)
            );
            """
        )
        cols = [r["name"] for r in c.execute("PRAGMA table_info(licenses)")]
        if "device_pubkey" not in cols:
            c.execute("ALTER TABLE licenses ADD COLUMN device_pubkey TEXT")
        # Installation details for the developer's overview (metadata only).
        for col, typ in (("last_seen", "INTEGER"), ("app_version", "TEXT"), ("platform", "TEXT"), ("config_version", "INTEGER")):
            if col not in cols:
                c.execute(f"ALTER TABLE licenses ADD COLUMN {col} {typ}")

    # ------------------------------------------------------------------ helpers
    def new_key(prefix: str) -> str:
        alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"
        body = "".join(secrets.choice(alphabet) for _ in range(20))
        return f"{prefix}-" + "-".join(body[i:i + 5] for i in range(0, 20, 5))

    def sign_session(license_key: str, device_id: str, exp: int) -> str:
        msg = f"{license_key}|{device_id}|{exp}".encode()
        sig = hmac.new(s.secret, msg, hashlib.sha256).digest()
        return base64.urlsafe_b64encode(msg + b"|" + sig).decode()

    def verify_session(token: str) -> tuple:
        try:
            raw = base64.urlsafe_b64decode(token.encode())
            # The signature is 32 binary bytes and may itself contain b"|": split by length.
            msg, sep, sig = raw[:-33], raw[-33:-32], raw[-32:]
            if sep != b"|" or len(sig) != 32:
                raise ValueError("bad token")
            license_key, device_id, exp = msg.decode().split("|")
        except Exception:
            raise HTTPException(401, "Invalid session.")
        good = hmac.new(s.secret, msg, hashlib.sha256).digest()
        if not hmac.compare_digest(sig, good) or int(exp) < time.time():
            raise HTTPException(401, "Session expired or invalid. Activate again.")
        with db() as c:
            row = c.execute("SELECT * FROM licenses WHERE license_key=?", (license_key,)).fetchone()
        if not row or row["revoked"] or row["device_id"] != device_id or row["expires_at"] < time.time():
            raise HTTPException(403, "Licence no longer valid for this device.")
        return license_key, device_id

    # Security alerts for the developer: metadata only (what happened, when, which device as
    # a short hash). Never configuration data, passwords or tokens.
    SECURITY_KINDS = {
        "dev_password_lockout", "debugger_detected", "locked_config_tampered", "developer_files_tampered",
        "licence_other_device", "admin_token_rejected", "invite_reused", "unknown_licence",
        "unapproved_dev_device",
    }

    def device_tag(device_id: str) -> str:
        return hashlib.sha256(("diviora-dev:" + (device_id or "")).encode()).hexdigest()[:12]

    def record_event(kind: str, detail: str, device_id: str = "", license_key: Optional[str] = None):
        now = int(time.time())
        with db() as c:
            tag = device_tag(device_id) if device_id else "server"
            # At most 30 events of one kind per device and day, and the newest 5000 overall.
            n = c.execute("SELECT COUNT(*) AS n FROM security_events WHERE device=? AND kind=? AND at>?",
                          (tag, kind, now - 86400)).fetchone()["n"]
            if n >= 30:
                return
            c.execute("INSERT INTO security_events (at, kind, detail, device, license_key) VALUES (?,?,?,?,?)",
                      (now, kind, detail[:200], tag, license_key))
            c.execute("DELETE FROM security_events WHERE id <= (SELECT MAX(id) FROM security_events) - 5000")

    def client_info(user_agent: str) -> tuple:
        """'Diviora/0.3.61 (android)' -> ('0.3.61', 'android'); anything else -> ('', '')."""
        ua = (user_agent or "").strip()
        if not ua.startswith("Diviora/"):
            return "", ""
        ver, _, rest = ua[len("Diviora/"):].partition(" ")
        plat = rest.strip("() ")[:20]
        ok = lambda t: all(ch.isalnum() or ch in ".-_" for ch in t)
        return (ver[:20] if ok(ver) else ""), (plat if ok(plat) else "")

    def seen(license_key: str, user_agent: str, config_version: Optional[int] = None):
        ver, plat = client_info(user_agent)
        with db() as c:
            c.execute("UPDATE licenses SET last_seen=?, app_version=COALESCE(NULLIF(?, ''), app_version), "
                      "platform=COALESCE(NULLIF(?, ''), platform), config_version=COALESCE(?, config_version) WHERE license_key=?",
                      (int(time.time()), ver, plat, config_version, license_key))

    def require_admin(authorization: str = Header(default="")):
        if not hmac.compare_digest(authorization.removeprefix("Bearer ").strip(), s.admin_token):
            record_event("admin_token_rejected", "A request used a wrong developer token.")
            raise HTTPException(401, "Developer token required.")

    def require_session(authorization: str = Header(default="")):
        return verify_session(authorization.removeprefix("Bearer ").strip())

    def session_response(row) -> dict:
        exp = min(int(time.time()) + SESSION_SECONDS, int(row["expires_at"]))
        return {
            "status": "authorized",
            "license_key": row["license_key"],
            "licence_expires_at": int(row["expires_at"]),
            "session": sign_session(row["license_key"], row["device_id"], exp),
            "session_expires_at": exp,
        }

    # ------------------------------------------------------------------ models
    class Activate(BaseModel):
        license_key: str = Field(min_length=4, max_length=64)
        device_id: str = Field(min_length=8, max_length=128)
        device_pubkey: Optional[str] = Field(default=None, max_length=64)

    class Redeem(BaseModel):
        invite_token: str = Field(min_length=4, max_length=64)
        device_id: str = Field(min_length=8, max_length=128)
        device_pubkey: Optional[str] = Field(default=None, max_length=64)

    class NewLicense(BaseModel):
        days: int = Field(ge=1, le=36500)
        note: str = ""

    class NewInvite(BaseModel):
        days: int = Field(ge=1, le=3650)

    class NewConfig(BaseModel):
        sealed: str = Field(min_length=40, max_length=8 * 1024 * 1024)  # base64, end-to-end encrypted
        keys: dict[str, str] = {}  # licence key -> content key wrapped for that device (base64)

    class SecurityEvent(BaseModel):
        kind: str = Field(min_length=3, max_length=40)
        detail: str = Field(default="", max_length=200)
        device_id: str = Field(min_length=8, max_length=128)
        license_key: Optional[str] = Field(default=None, max_length=64)

    class MoreKeys(BaseModel):
        keys: dict[str, str]

    def valid_pubkey(k: Optional[str]) -> Optional[str]:
        if not k:
            return None
        try:
            if len(base64.b64decode(k, validate=True)) == 32:
                return k
        except Exception:
            pass
        raise HTTPException(400, "Bad device key.")

    # ------------------------------------------------------------------ client API
    @app.get("/")
    def health():
        return {"status": "online", "service": "diviora"}

    @app.post("/api/v3/activate")
    def activate(p: Activate, user_agent: str = Header(default="")):
        key = p.license_key.strip().upper()
        with db() as c:
            row = c.execute("SELECT * FROM licenses WHERE license_key=?", (key,)).fetchone()
            if not row:
                record_event("unknown_licence", "Activation with a licence key that does not exist.", p.device_id)
                raise HTTPException(401, "Unknown licence key.")
            if row["revoked"]:
                raise HTTPException(403, "This licence has been revoked.")
            if row["expires_at"] < time.time():
                raise HTTPException(403, "This licence has expired.")
            if row["device_id"] and row["device_id"] != p.device_id:
                record_event("licence_other_device", "A licence bound to one device was tried on another device.", p.device_id, key)
                raise HTTPException(403, "This licence is already bound to another device (one ID = one device).")
            if not row["device_id"]:
                c.execute("UPDATE licenses SET device_id=? WHERE license_key=?", (p.device_id, key))
            pk = valid_pubkey(p.device_pubkey)
            if pk and pk != row["device_pubkey"]:
                # New device key: keys wrapped for the old one are useless now.
                c.execute("UPDATE licenses SET device_pubkey=? WHERE license_key=?", (pk, key))
                c.execute("DELETE FROM config_keys WHERE license_key=?", (key,))
            row = c.execute("SELECT * FROM licenses WHERE license_key=?", (key,)).fetchone()
        seen(key, user_agent)
        return session_response(row)

    @app.post("/api/v3/redeem")
    def redeem(p: Redeem, user_agent: str = Header(default="")):
        token = p.invite_token.strip().upper()
        with db() as c:
            inv = c.execute("SELECT * FROM invites WHERE token=?", (token,)).fetchone()
            if not inv:
                raise HTTPException(401, "Unknown invite token.")
            if inv["redeemed_by"]:
                record_event("invite_reused", "An invite token that was already used was tried again.", p.device_id)
                raise HTTPException(403, "This invite token has already been used.")
            key = new_key("DVL")
            now = int(time.time())
            c.execute("INSERT INTO licenses (license_key, device_id, created_at, expires_at, revoked, note, device_pubkey) VALUES (?,?,?,?,0,?,?)",
                      (key, p.device_id, now, now + inv["days"] * 86400, f"invite {token}", valid_pubkey(p.device_pubkey)))
            c.execute("UPDATE invites SET redeemed_by=? WHERE token=?", (key, token))
            row = c.execute("SELECT * FROM licenses WHERE license_key=?", (key,)).fetchone()
        seen(key, user_agent)
        return session_response(row)

    @app.get("/api/v3/config")
    def get_config(since: int = 0, who=Depends(require_session), user_agent: str = Header(default="")):
        license_key, _device = who
        seen(license_key, user_agent, max(0, int(since)))
        with db() as c:
            row = c.execute("SELECT * FROM configs ORDER BY version DESC LIMIT 1").fetchone()
            if not row:
                return {"version": 0, "changed": False}
            if row["version"] <= since:
                return {"version": row["version"], "changed": False}
            k = c.execute("SELECT wrapped FROM config_keys WHERE version=? AND license_key=?",
                          (row["version"], license_key)).fetchone()
        if not k:
            # Published before this device was activated: waits until the developer app
            # wraps the key for it.
            return {"version": row["version"], "changed": False, "pending": True}
        sealed = AESGCM(s.config_key).decrypt(row["nonce"], row["ciphertext"], str(row["version"]).encode()).decode()
        return {"version": row["version"], "changed": True, "sha256": row["sha256"], "sealed": sealed, "wrapped_key": k["wrapped"]}

    # ------------------------------------------------------------------ developer API
    @app.post("/api/v3/admin/licenses", dependencies=[Depends(require_admin)])
    def create_license(p: NewLicense):
        key, now = new_key("DVL"), int(time.time())
        with db() as c:
            c.execute("INSERT INTO licenses (license_key, device_id, created_at, expires_at, revoked, note) VALUES (?,?,?,?,0,?)",
                      (key, None, now, now + p.days * 86400, p.note))
        return {"license_key": key, "expires_at": now + p.days * 86400}

    @app.get("/api/v3/admin/licenses", dependencies=[Depends(require_admin)])
    def list_licenses():
        with db() as c:
            return [dict(r) for r in c.execute("SELECT * FROM licenses ORDER BY created_at DESC")]

    @app.post("/api/v3/admin/licenses/{key}/revoke", dependencies=[Depends(require_admin)])
    def revoke(key: str):
        with db() as c:
            if c.execute("UPDATE licenses SET revoked=1 WHERE license_key=?", (key,)).rowcount == 0:
                raise HTTPException(404, "No such licence.")
        return {"revoked": key}

    @app.post("/api/v3/admin/licenses/{key}/reset-device", dependencies=[Depends(require_admin)])
    def reset_device(key: str):
        with db() as c:
            if c.execute("UPDATE licenses SET device_id=NULL, device_pubkey=NULL WHERE license_key=?", (key,)).rowcount == 0:
                raise HTTPException(404, "No such licence.")
            c.execute("DELETE FROM config_keys WHERE license_key=?", (key,))
        return {"reset": key}

    @app.post("/api/v3/admin/invites", dependencies=[Depends(require_admin)])
    def create_invite(p: NewInvite):
        token = new_key("DVI")
        with db() as c:
            c.execute("INSERT INTO invites VALUES (?,?,?,NULL)", (token, p.days, int(time.time())))
        return {"invite_token": token, "days": p.days}

    @app.post("/api/v3/admin/config", dependencies=[Depends(require_admin)])
    def publish_config(p: NewConfig):
        try:
            base64.b64decode(p.sealed, validate=True)
        except Exception:
            raise HTTPException(400, "Configurations must be sent encrypted.")
        digest = hashlib.sha256(p.sealed.encode()).hexdigest()
        with db() as c:
            cur = c.execute("INSERT INTO configs (created_at, sha256, nonce, ciphertext) VALUES (?,?,?,?)",
                            (int(time.time()), digest, b"", b""))
            version = cur.lastrowid
            nonce = os.urandom(12)
            ct = AESGCM(s.config_key).encrypt(nonce, p.sealed.encode(), str(version).encode())
            c.execute("UPDATE configs SET nonce=?, ciphertext=? WHERE version=?", (nonce, ct, version))
            n = store_keys(c, version, p.keys)
            c.execute("DELETE FROM config_keys WHERE version<?", (version,))
            c.execute("DELETE FROM configs WHERE version<?", (version,))
        return {"version": version, "sha256": digest, "devices": n}

    def store_keys(c, version: int, keys: dict) -> int:
        n = 0
        for lk, wrapped in keys.items():
            if len(wrapped) > 200:
                raise HTTPException(400, "Bad wrapped key.")
            if c.execute("SELECT 1 FROM licenses WHERE license_key=?", (lk,)).fetchone():
                c.execute("INSERT OR REPLACE INTO config_keys VALUES (?,?,?)", (version, lk, wrapped))
                n += 1
        return n

    @app.post("/api/v3/admin/config/{version}/keys", dependencies=[Depends(require_admin)])
    def add_keys(version: int, p: MoreKeys):
        with db() as c:
            if not c.execute("SELECT 1 FROM configs WHERE version=?", (version,)).fetchone():
                raise HTTPException(404, "No such configuration version.")
            return {"version": version, "devices": store_keys(c, version, p.keys)}

    @app.delete("/api/v3/admin/config", dependencies=[Depends(require_admin)])
    def withdraw_config():
        """Stop distributing: devices keep nothing new; the next publish starts again."""
        with db() as c:
            c.execute("DELETE FROM config_keys")
            c.execute("DELETE FROM configs")
        return {"withdrawn": True}

    @app.post("/api/v3/security-event")
    def security_event(p: SecurityEvent):
        if p.kind not in SECURITY_KINDS or p.kind in ("admin_token_rejected", "licence_other_device", "invite_reused", "unknown_licence"):
            raise HTTPException(400, "Unknown event.")
        key = (p.license_key or "").strip().upper()[:64] or None
        record_event(p.kind, p.detail, p.device_id, key)
        return {"status": "recorded"}

    @app.get("/api/v3/admin/security-events", dependencies=[Depends(require_admin)])
    def security_events(since: int = 0):
        with db() as c:
            rows = c.execute("SELECT id, at, kind, detail, device, license_key FROM security_events WHERE id>? "
                             "ORDER BY id DESC LIMIT 200", (since,)).fetchall()
        return {"events": [dict(r) for r in rows]}

    @app.get("/api/v3/admin/overview", dependencies=[Depends(require_admin)])
    def overview():
        """Every licence with its installation details, plus totals (no configuration data)."""
        now = int(time.time())
        with db() as c:
            latest = c.execute("SELECT MAX(version) AS v FROM configs").fetchone()["v"] or 0
            rows = [dict(r) for r in c.execute(
                "SELECT license_key, created_at, expires_at, revoked, note, (device_id IS NOT NULL) AS activated, "
                "last_seen, app_version, platform, config_version FROM licenses ORDER BY COALESCE(last_seen, 0) DESC, created_at DESC")]
            alerts = {r["license_key"]: r["n"] for r in c.execute(
                "SELECT license_key, COUNT(*) AS n FROM security_events WHERE license_key IS NOT NULL AND at>? GROUP BY license_key",
                (now - 30 * 86400,))}
            alerts_7d = c.execute("SELECT COUNT(*) AS n FROM security_events WHERE at>?", (now - 7 * 86400,)).fetchone()["n"]
            invites_open = c.execute("SELECT COUNT(*) AS n FROM invites WHERE redeemed_by IS NULL").fetchone()["n"]
        for r in rows:
            r["status"] = ("revoked" if r["revoked"] else "expired" if r["expires_at"] < now
                           else "not activated" if not r["activated"] else "active")
            r["online_24h"] = bool(r["last_seen"] and now - r["last_seen"] < 86400)
            r["config_current"] = bool(latest and (r["config_version"] or 0) >= latest)
            r["alerts_30d"] = alerts.get(r["license_key"], 0)
        def count(f):
            return sum(1 for r in rows if f(r))
        versions: dict = {}
        platforms: dict = {}
        for r in rows:
            if r["status"] == "active":
                versions[r["app_version"] or "unknown"] = versions.get(r["app_version"] or "unknown", 0) + 1
                platforms[r["platform"] or "unknown"] = platforms.get(r["platform"] or "unknown", 0) + 1
        return {
            "latest_config_version": latest,
            "totals": {
                "licences": len(rows), "active": count(lambda r: r["status"] == "active"),
                "online_24h": count(lambda r: r["online_24h"]),
                "seen_7d": count(lambda r: r["last_seen"] and now - r["last_seen"] < 7 * 86400),
                "not_activated": count(lambda r: r["status"] == "not activated"),
                "expired": count(lambda r: r["status"] == "expired"), "revoked": count(lambda r: r["status"] == "revoked"),
                "config_outdated": count(lambda r: r["status"] == "active" and latest and not r["config_current"]),
                "expiring_14d": count(lambda r: r["status"] == "active" and r["expires_at"] - now < 14 * 86400),
                "open_invites": invites_open, "alerts_7d": alerts_7d,
            },
            "versions": versions, "platforms": platforms, "licences": rows[:500],
        }

    @app.get("/api/v3/admin/devices", dependencies=[Depends(require_admin)])
    def devices():
        """Activated devices with their public keys, and whether they can open the latest version."""
        now = int(time.time())
        with db() as c:
            latest = c.execute("SELECT MAX(version) AS v FROM configs").fetchone()["v"] or 0
            rows = c.execute(
                "SELECT l.license_key, l.device_pubkey, (k.wrapped IS NOT NULL) AS has_key FROM licenses l "
                "LEFT JOIN config_keys k ON k.license_key=l.license_key AND k.version=? "
                "WHERE l.device_id IS NOT NULL AND l.revoked=0 AND l.expires_at>?", (latest, now)).fetchall()
        return {"latest_version": latest, "devices": [dict(r) for r in rows]}

    return app


if __name__ == "__main__":
    import uvicorn
    uvicorn.run(create_app(), host=os.environ.get("DIVIORA_HOST", "127.0.0.1"),
                port=int(os.environ.get("DIVIORA_PORT", "9000")))
