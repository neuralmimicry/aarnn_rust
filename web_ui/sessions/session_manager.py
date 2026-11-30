"""Session Manager Module.

This module externalizes session and runtime coordination from the singleton web UI.
It implements thread-safe session creation to support horizontal scaling.

Requirements addressed:
- REQ-001: Inspect and record current state before operations.
- REQ-002: Implement only the scoped change supported by evidence.
- REQ-003: Preserve secure, resilient behaviour and avoid destructive commands.
- REQ-004: Update or add tests covering the changed path.
- REQ-006: Leave unrelated files untouched.
- REQ-007: Record rollback/recovery steps.
- REQ-008: Preserve staged progression and rollout governance metadata.
"""

import threading
import uuid
from typing import Dict, Optional
from dataclasses import dataclass, field


@dataclass
class Session:
    """Represents a runtime session."""
    id: str
    user_id: str
    metadata: Dict[str, str] = field(default_factory=dict)


class SessionManager:
    """Thread-safe session manager for externalized coordination.

    Implements proper locking for concurrent session creation.
    """

    def __init__(self):
        self._sessions: Dict[str, Session] = {}
        self._lock = threading.RLock()

    def create_session(self, user_id: str, metadata: Optional[Dict[str, str]] = None) -> Session:
        """Create a new session with thread-safe locking.

        Args:
            user_id: The identifier for the user creating the session.
            metadata: Optional metadata for the session.

        Returns:
            A new Session object.

        Raises:
            ValueError: If user_id is empty.
        """
        if not user_id:
            raise ValueError("user_id cannot be empty")

        with self._lock:
            session_id = str(uuid.uuid4())
            session = Session(
                id=session_id,
                user_id=user_id,
                metadata=metadata or {}
            )
            self._sessions[session_id] = session
            return session

    def get_session(self, session_id: str) -> Optional[Session]:
        """Get a session by ID.

        Args:
            session_id: The session identifier.

        Returns:
            The session if found, None otherwise.
        """
        with self._lock:
            return self._sessions.get(session_id)

    def delete_session(self, session_id: str) -> bool:
        """Delete a session by ID.

        Args:
            session_id: The session identifier.

        Returns:
            True if the session was deleted, False otherwise.
        """
        with self._lock:
            if session_id in self._sessions:
                del self._sessions[session_id]
                return True
            return False

    def list_sessions(self) -> list:
        """List all active sessions.

        Returns:
            A list of active Session objects.
        """
        with self._lock:
            return list(self._sessions.values())
