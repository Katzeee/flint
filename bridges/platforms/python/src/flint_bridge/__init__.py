"""Reusable components for host-owned Python Bridges."""

from .companion import CompanionTarget as CompanionTarget
from .connection.bridge_manager import BridgeManager as BridgeManager
from .connection.errors import (
    BridgeBusyError as BridgeBusyError,
    BridgeCreationError as BridgeCreationError,
    BridgeStoppedError as BridgeStoppedError,
)
from .execution.session import (
    ExecutionError as ExecutionError,
    ExecutionSession as ExecutionSession,
)

__version__ = "0.1.0"
