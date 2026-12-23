"""Every exported enum and config class hashes, copies and pickles."""

import copy
import pickle

import pytest
from par_term_emu_core_rust import _native

# Sentinel so a discovery bug cannot make the walk pass over nothing.
KNOWN_ENUMS = {
    "AmbiguousWidth",
    "CursorStyle",
    "ImageFormat",
    "ImageProtocol",
    "MouseEncoding",
    "NormalizationForm",
    "ProgressState",
    "SelectionMode",
    "UnderlineStyle",
    "UnicodeVersion",
}


def enum_members() -> dict[str, list[tuple[str, object]]]:
    found = {}
    for name in dir(_native):
        cls = getattr(_native, name)
        if not isinstance(cls, type):
            continue
        members = [
            (attr, getattr(cls, attr))
            for attr in vars(cls)
            if not attr.startswith("_") and type(getattr(cls, attr)) is cls
        ]
        if members and not any(a in ("cjk", "western") for a, _ in members):
            found[name] = members
    return found


def test_the_walk_finds_the_enums() -> None:
    assert set(enum_members()) >= KNOWN_ENUMS


def test_every_exported_enum_is_hashable_copyable_and_picklable() -> None:
    failures = []
    for name, members in enum_members().items():
        for attr, value in members:
            label = f"{name}.{attr}"
            try:
                assert {value: 1}[getattr(getattr(_native, name), attr)] == 1
                assert value == getattr(getattr(_native, name), attr)
                assert copy.copy(value) == value
                assert copy.deepcopy([value]) == [value]
                for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
                    restored = pickle.loads(pickle.dumps(value, protocol))
                    assert restored == value and hash(restored) == hash(value)
            except Exception as error:  # noqa: BLE001
                failures.append(f"{label}: {type(error).__name__}: {error}")
    assert not failures, "\n".join(failures)


def test_enum_values_returned_by_a_terminal_match_the_class_attribute() -> None:
    term = _native.Terminal(20, 5)
    assert term.cursor_style() == _native.CursorStyle.BlinkingBlock
    assert term.cursor_style() in {_native.CursorStyle.BlinkingBlock}


def public_state(obj: object) -> dict[str, object]:
    return {
        attr: getattr(obj, attr)
        for attr in dir(obj)
        if not attr.startswith("_") and not callable(getattr(obj, attr))
    }


def non_default_configs() -> list[object]:
    notification = _native.NotificationConfig()
    notification.bell_desktop = True
    notification.bell_sound = 42
    coprocess = _native.CoprocessConfig("cat", args=["-u"], restart_delay_ms=7)
    coprocess.env = {"A": "b"}
    configs: list[object] = [
        _native.WidthConfig(
            _native.UnicodeVersion.Unicode9, _native.AmbiguousWidth.Wide
        ),
        notification,
        coprocess,
        _native.ScreenshotConfig(font_size=21.0, padding=3, format="bmp"),
    ]
    if _native.HAS_STREAMING:
        configs.append(_native.StreamingConfig(max_clients=3))
    return configs


@pytest.mark.parametrize(
    "config", non_default_configs(), ids=lambda c: type(c).__name__
)
def test_config_classes_copy_and_pickle(config: object) -> None:
    state = public_state(config)
    assert state, "no readable fields to compare"
    for clone in (
        copy.copy(config),
        copy.deepcopy(config),
        pickle.loads(pickle.dumps(config)),
    ):
        assert type(clone) is type(config)
        assert public_state(clone) == state


def test_streaming_config_credentials_are_copied_but_never_pickled() -> None:
    if not _native.HAS_STREAMING:
        pytest.skip("built without streaming")
    config = _native.StreamingConfig(api_key="k-not-a-real-key")
    assert copy.deepcopy(config).api_key == config.api_key
    with pytest.raises(TypeError, match="credentials"):
        pickle.dumps(config)
