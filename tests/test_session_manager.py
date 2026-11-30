"""Tests for SessionManager.

These tests cover the session manager implementation to satisfy REQ-004.
"""

import pytest
import threading
from web_ui.sessions.session_manager import SessionManager, Session


class TestSessionManager:
    """Test cases for SessionManager."""

    def test_create_session(self):
        """Test creating a new session."""
        manager = SessionManager()
        session = manager.create_session("user1", {"key": "value"})
        assert session.id is not None
        assert session.user_id == "user1"
        assert session.metadata == {"key": "value"}

    def test_create_session_no_metadata(self):
        """Test creating a session without metadata."""
        manager = SessionManager()
        session = manager.create_session("user2")
        assert session.id is not None
        assert session.user_id == "user2"
        assert session.metadata == {}

    def test_get_session(self):
        """Test retrieving a session by ID."""
        manager = SessionManager()
        session = manager.create_session("user3")
        retrieved = manager.get_session(session.id)
        assert retrieved is not None
        assert retrieved.id == session.id

    def test_get_nonexistent_session(self):
        """Test retrieving a non-existent session."""
        manager = SessionManager()
        result = manager.get_session("nonexistent")
        assert result is None

    def test_delete_session(self):
        """Test deleting a session."""
        manager = SessionManager()
        session = manager.create_session("user4")
        assert manager.delete_session(session.id)
        assert manager.get_session(session.id) is None

    def test_delete_nonexistent_session(self):
        """Test deleting a non-existent session."""
        manager = SessionManager()
        assert not manager.delete_session("nonexistent")

    def test_list_sessions(self):
        """Test listing all sessions."""
        manager = SessionManager()
        manager.create_session("user5")
        manager.create_session("user6")
        sessions = manager.list_sessions()
        assert len(sessions) == 2

    def test_thread_safety(self):
        """Test thread safety of session creation."""
        manager = SessionManager()
        num_threads = 100
        threads = []

        def create_session():
            try:
                manager.create_session(f"thread_user_{threading.current_thread().name}")
            except Exception:
                pass

        for i in range(num_threads):
            t = threading.Thread(target=create_session)
            threads.append(t)
            t.start()

        for t in threads:
            t.join()

        sessions = manager.list_sessions()
        # All sessions should be unique
        assert len(sessions) == num_threads

    def test_create_session_empty_user_id(self):
        """Test creating a session with empty user_id raises ValueError."""
        manager = SessionManager()
        with pytest.raises(ValueError):
            manager.create_session("")
