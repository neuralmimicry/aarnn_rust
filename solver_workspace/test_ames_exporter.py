import pytest
import json
from unittest.mock import patch, MagicMock
from ames_exporter import AMESExporter


class TestAMESExporter:
    """Comprehensive unit tests for AMESExporter with non-tautological assertions."""
    
    def test_initialize_success(self):
        """Test successful initialization with valid config."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        result = exporter.initialize()
        assert result is True
        assert exporter._initialized is True
        assert exporter._metrics_collected == 0
    
    def test_initialize_disabled(self):
        """Test initialization returns False when exporter is disabled."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": False,
            "interval_seconds": 30,
            "metrics": {}
        }
        result = exporter.initialize()
        assert result is False
        assert exporter._initialized is False
    
    def test_initialize_invalid_interval(self):
        """Test initialization raises ValueError for non-positive interval."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": -5,
            "metrics": {}
        }
        with pytest.raises(ValueError, match="Interval must be positive"):
            exporter.initialize()
    
    def test_initialize_missing_interval(self):
        """Test initialization succeeds when interval_seconds is missing."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "metrics": {}
        }
        result = exporter.initialize()
        assert result is True
    
    def test_collect_metrics_initialized(self):
        """Test metrics collection when already initialized."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {"custom_metric": 42}
        }
        exporter.initialize()
        metrics = exporter.collect_metrics()
        assert "ames_web_scrapes" in metrics
        assert metrics["custom_metric"] == 42
        assert metrics["initialized"] is True
    
    def test_collect_metrics_not_initialized(self):
        """Test that collect_metrics initializes exporter if not initialized."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        # Should not raise exception
        metrics = exporter.collect_metrics()
        assert "ames_web_scrapes" in metrics
        assert metrics["initialized"] is True
    
    def test_get_status(self):
        """Test status reporting returns correct state."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {"test": 1}
        }
        exporter.initialize()
        exporter._metrics_collected = 5
        status = exporter.get_status()
        assert status["initialized"] is True
        assert status["metrics_collected"] == 5
        assert "test" in status["config"]
    
    def test_reset_success(self):
        """Test successful reset of exporter state."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        exporter.initialize()
        exporter._metrics_collected = 10
        result = exporter.reset()
        assert result is True
        assert exporter._metrics_collected == 0
        assert exporter._initialized is False
    
    def test_reset_failure(self):
        """Test reset returns False when exception occurs."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        exporter.initialize()
        exporter._metrics_collected = 10
        # Simulate exception in reset
        with patch.object(exporter, '_metrics_collected', new_callable=property) as mock_prop:
            mock_prop.fget = lambda self: 10
            mock_prop.fset = lambda self, value: (_ for _ in ()).throw(Exception("Reset failed"))
            result = exporter.reset()
            assert result is False
    
    def test_collect_metrics_with_custom_metrics(self):
        """Test that custom metrics are preserved and ames_web_scrapes is added."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {
                "cpu_usage": 75.5,
                "memory_usage": 60.2,
                "disk_io": 100
            }
        }
        exporter.initialize()
        metrics = exporter.collect_metrics()
        assert metrics["cpu_usage"] == 75.5
        assert metrics["memory_usage"] == 60.2
        assert metrics["disk_io"] == 100
        assert "ames_web_scrapes" in metrics
    
    def test_get_status_with_metrics(self):
        """Test status includes current metrics snapshot."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {"key": "value"}
        }
        exporter.initialize()
        exporter._metrics_collected = 100
        status = exporter.get_status()
        assert status["metrics_collected"] == 100
        assert status["config"]["metrics"]["key"] == "value"
    
    def test_initialize_with_empty_metrics(self):
        """Test initialization with empty metrics dict."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        result = exporter.initialize()
        assert result is True
        metrics = exporter.collect_metrics()
        assert metrics["ames_web_scrapes"] == 0
        assert metrics["initialized"] is True
    
    def test_collect_metrics_after_reset(self):
        """Test that metrics collection works after reset."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        exporter.initialize()
        exporter._metrics_collected = 50
        exporter.reset()
        metrics = exporter.collect_metrics()
        assert metrics["initialized"] is True
        assert "ames_web_scrapes" in metrics
    
    def test_get_status_after_reset(self):
        """Test status reflects reset state."""
        exporter = AMESExporter()
        exporter.config = {
            "enabled": True,
            "interval_seconds": 30,
            "metrics": {}
        }
        exporter.initialize()
        exporter._metrics_collected = 50
        exporter.reset()
        status = exporter.get_status()
        assert status["initialized"] is False
        assert status["metrics_collected"] == 0
