"""Exercise the fixture's log-copy failure without starting a compositor."""

from types import SimpleNamespace

import pytest

import conftest


def test_log_copy_failure_still_closes_environment(tmp_path, monkeypatch):
    log_dir = tmp_path / "runtime"
    log_dir.mkdir()
    (log_dir / "sway.log").touch()
    env = SimpleNamespace(dir=log_dir, close=lambda: (log_dir / "sway.log").unlink())
    (tmp_path / "saved/fixture-test/sway.log").mkdir(parents=True)
    request = SimpleNamespace(
        config=SimpleNamespace(getoption=lambda _: tmp_path / "saved"),
        node=SimpleNamespace(name="fixture-test", get_closest_marker=lambda _: None),
    )
    with monkeypatch.context() as patch:
        patch.setattr(conftest.lockenv, "LockEnv", lambda *_: env)
        fixture = conftest.lock_env.__wrapped__(None, request)
        next(fixture)
        with pytest.raises(IsADirectoryError):
            next(fixture)
    assert not (log_dir / "sway.log").exists()
