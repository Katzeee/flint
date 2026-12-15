"""Shared host-settings normalization and Bridge status formatting."""


def normalize_port(value, *, allow_zero=True):
    """Normalize a port value; None/blank (and 0 when allow_zero) selects this machine's port."""
    if value is None:
        return None
    if isinstance(value, str):
        value = value.strip()
        if not value:
            return None
    try:
        port = int(value)
    except (TypeError, ValueError):
        raise ValueError("Port must be between 1 and 65535") from None
    if port == 0 and allow_zero:
        return None
    if port < 1 or port > 65535:
        raise ValueError("Port must be between 1 and 65535")
    return port


def connection_label(snapshot):
    return snapshot["connection"]["state"].replace("_", " ").title() if snapshot else "Stopped"


def connection_obstacle(snapshot):
    obstacle = snapshot["connection"].get("obstacle") if snapshot else None
    return obstacle["message"] if obstacle else None


def active_summary(snapshot):
    if not snapshot:
        return "—"
    active = snapshot["settings"]
    port = snapshot.get("resolved_port") or active.get("port")
    endpoint = "{}:{}".format(active["address"], port) if port else active["address"]
    return "{} · {}".format(endpoint, active["name"])


def settings_differ(saved, snapshot):
    if not snapshot:
        return False
    active = snapshot["settings"]
    return saved != {**active, "port": active.get("port")}
