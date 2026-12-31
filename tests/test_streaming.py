"""Comprehensive tests for terminal streaming functionality.

Tests WebSocket-based terminal streaming with multiple clients, authentication,
resizing, and concurrent operations.

Clients connect with close_timeout=1: when a test closes while unread broadcast
messages are still queued client-side, the websockets library's assembler hits
its queue bounds and pauses its reader, so close() blocks for the full
close_timeout regardless of server behavior (the server breaks its session loop
and replies with a Close frame promptly). Keep close_timeout small for those,
and use WAIT where the test asserts on the close handshake itself.
"""

from __future__ import annotations

import asyncio
import functools
import os
import signal
import socket
import sys
import time

import pytest
import pytest_asyncio
from conftest import WAIT, wait_for

# Streaming is optional, so skip all tests if not available. websockets is a
# separate optional dependency; par_term_emu_core_rust always exposes the
# streaming classes but they raise RuntimeError at construction if the
# `streaming` feature wasn't enabled at build time, so probe that too.
pytest.importorskip("websockets")

import websockets
from par_term_emu_core_rust import (
    PtyTerminal,
    StreamingConfig,
    StreamingServer,
    decode_client_message,
    decode_server_message,
    encode_client_message,
)

try:
    StreamingConfig()
except (RuntimeError, TypeError):
    pytest.skip("Streaming feature not built", allow_module_level=True)


# Fixtures

connect = functools.partial(websockets.connect, close_timeout=1, open_timeout=WAIT)


async def read_output(websocket, marker: str, seen: str = "") -> str:
    """Read output messages until ``marker`` shows; return all of their text."""
    async with asyncio.timeout(WAIT):
        while marker not in seen:
            message = decode_server_message(await websocket.recv())
            if message["type"] == "output":
                seen += message["data"]
    return seen


async def read_greeting(websocket) -> dict:
    message = await asyncio.wait_for(websocket.recv(), timeout=WAIT)
    decoded = decode_server_message(message)
    assert decoded["type"] == "connected"
    return decoded


def port_open(port: int) -> bool:
    """Whether the streaming server's TCP port accepts connections.

    The server binds on its own background thread, so this (polled via
    ``wait_for``) is the readiness observable; ``server.addr`` is only the
    configured address, set before the listener exists.
    """
    with socket.socket() as sock:
        sock.settimeout(0.1)
        return sock.connect_ex(("127.0.0.1", port)) == 0


@pytest.fixture
def streaming_port():
    """Get an available port for testing."""
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


@pytest.fixture
def pty_terminal():
    """Create a PTY terminal for testing."""
    term = PtyTerminal(80, 24)
    term.spawn_shell()
    yield term
    # Cleanup
    try:
        term.write_str("exit\n")
    except Exception:  # noqa: BLE001, S110
        pass


# Async fixtures need pytest_asyncio's decorator in strict mode (the default);
# a plain @pytest.fixture async generator is left unhandled and every test
# requesting it errors at setup.
@pytest_asyncio.fixture
async def streaming_server(pty_terminal, streaming_port):
    """Create and start a streaming server."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()

    # The listener binds on a background thread; wait for it. Blocking the
    # test loop here is safe — the server runs on its own thread + runtime.
    wait_for(lambda: port_open(streaming_port))

    yield server, streaming_port

    # Cleanup
    try:
        server.shutdown("test shutdown")
    except Exception:  # noqa: BLE001, S110
        pass


# Configuration Tests


def test_streaming_config_creation():
    """Test creating streaming configuration."""
    config = StreamingConfig()
    assert config.max_clients == 1000
    assert config.send_initial_screen is True
    assert config.keepalive_interval == 30
    assert config.default_read_only is True
    assert config.max_sessions == 10
    assert config.session_idle_timeout == 900


def test_streaming_config_custom():
    """Test custom streaming configuration."""
    config = StreamingConfig(
        max_clients=10,
        send_initial_screen=False,
        keepalive_interval=60,
        default_read_only=True,
    )

    assert config.max_clients == 10
    assert config.send_initial_screen is False
    assert config.keepalive_interval == 60
    assert config.default_read_only is True


def test_streaming_config_allow_legacy_password_hashes_roundtrip():
    """SEC-002: the legacy-hash opt-in kwarg defaults False and round-trips."""
    config = StreamingConfig()
    assert config.allow_legacy_password_hashes is False

    config = StreamingConfig(allow_legacy_password_hashes=True)
    assert config.allow_legacy_password_hashes is True

    config = StreamingConfig()
    config.allow_legacy_password_hashes = True
    assert config.allow_legacy_password_hashes is True
    config.allow_legacy_password_hashes = False
    assert config.allow_legacy_password_hashes is False


def test_streaming_config_setters():
    """Test streaming configuration setters."""
    config = StreamingConfig()

    config.max_clients = 500
    assert config.max_clients == 500

    config.send_initial_screen = False
    assert config.send_initial_screen is False

    config.keepalive_interval = 120
    assert config.keepalive_interval == 120

    config.default_read_only = True
    assert config.default_read_only is True

    config.max_sessions = 5
    assert config.max_sessions == 5

    config.session_idle_timeout = 600
    assert config.session_idle_timeout == 600


def test_streaming_config_repr():
    """Test streaming configuration string representation."""
    config = StreamingConfig(max_clients=100)
    repr_str = repr(config)

    assert "StreamingConfig" in repr_str
    assert "max_clients=100" in repr_str


def test_streaming_config_api_key_default_none():
    """Test that api_key defaults to None."""
    config = StreamingConfig()
    assert config.api_key is None


def test_streaming_config_api_key_constructor():
    """Test setting api_key via constructor."""
    config = StreamingConfig(api_key="my-secret-key")
    assert config.api_key == "my-secret-key"


def test_streaming_config_api_key_setter():
    """Test setting api_key via setter."""
    config = StreamingConfig()
    assert config.api_key is None
    config.api_key = "new-key"
    assert config.api_key == "new-key"
    config.api_key = None
    assert config.api_key is None


def test_streaming_config_api_key_repr():
    """Test that api_key is masked in repr."""
    config = StreamingConfig(api_key="secret")
    repr_str = repr(config)
    assert "api_key=***" in repr_str
    assert "secret" not in repr_str


# Server Creation and Management Tests


def test_server_creation(pty_terminal, streaming_port):
    """Test creating a streaming server."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    assert server is not None


def test_server_creation_with_config(pty_terminal, streaming_port):
    """Test creating a streaming server with custom config."""
    config = StreamingConfig(max_clients=50)
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}", config)
    assert server is not None


def test_server_start_stop(pty_terminal, streaming_port):
    """Test starting and stopping the server."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")

    # Start server
    server.start()
    assert wait_for(lambda: port_open(streaming_port))

    # Server should be running (bound address is set once started)
    assert server.addr != ""

    # Stop server
    server.shutdown("test shutdown")

    # Server should be stopped (no clients remain)
    assert server.client_count() == 0


def test_server_client_count_no_clients(pty_terminal, streaming_port):
    """Test client count with no connected clients."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()

    # Readiness poll via a raw connect leaves a ghost connection the server
    # reaps at its next EOF check, so wait for the count to settle at 0
    # instead of asserting it the instant the port opens.
    assert wait_for(lambda: port_open(streaming_port) and server.client_count() == 0)

    server.shutdown("test shutdown")


@pytest.mark.asyncio
async def test_server_address(pty_terminal, streaming_port):
    """Test getting server address."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")

    # Address should be set
    addr = server.addr
    assert "127.0.0.1" in addr
    assert str(streaming_port) in addr


# WebSocket Connection Tests


@pytest.mark.asyncio
async def test_websocket_connection(streaming_server):
    """Test basic WebSocket connection."""
    _server, port = streaming_server

    uri = f"ws://127.0.0.1:{port}"

    async with connect(uri) as websocket:
        # Should be connected
        assert websocket.state.name == "OPEN"

        await read_greeting(websocket)


@pytest.mark.asyncio
async def test_websocket_close_handshake(pty_terminal, streaming_server):
    """Server replies with a Close frame instead of dropping TCP (RFC 6455).

    The server echoes the client's close code, so a normal close completes
    with 1000. 1006 (abnormal closure, bare EOF) is what happens when the
    server drops the stream without completing the closing handshake.

    Pending output is drained first: the websockets library pauses its reader
    once its recv queue exceeds its bounds, and close() then blocks for the
    full close_timeout regardless of server behavior (verified against the
    reference websockets.serve server — this is client-side backpressure, not
    a server stall).
    """
    _server, port = streaming_server
    uri = f"ws://127.0.0.1:{port}"

    websocket = await connect(uri, close_timeout=WAIT)
    await read_greeting(websocket)
    pty_terminal.write_str("echo drai''ned\n")
    await read_output(websocket, "drained")
    await websocket.close()
    assert websocket.close_code == 1000, (
        f"expected proper close handshake (1000), got {websocket.close_code}"
    )


@pytest.mark.asyncio
async def test_websocket_close_handshake_http(pty_terminal, streaming_port):
    """The axum HTTP path (/ws) also completes the closing handshake.

    enable_http=True swaps the raw tungstenite listener for the axum server
    serving web_term/; its session handler (handle_axum_websocket) must reply
    with a Close frame instead of dropping the sink — the same regression as
    the tungstenite path (see test_websocket_close_handshake).
    """
    config = StreamingConfig(enable_http=True)
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}", config)
    server.start()
    wait_for(lambda: port_open(streaming_port))

    try:
        uri = f"ws://127.0.0.1:{streaming_port}/ws"

        websocket = await connect(uri, close_timeout=WAIT)
        await read_greeting(websocket)
        pty_terminal.write_str("echo drai''ned\n")
        await read_output(websocket, "drained")
        await websocket.close()
        assert websocket.close_code == 1000, (
            f"expected proper close handshake (1000), got {websocket.close_code}"
        )
    finally:
        try:
            server.shutdown("test shutdown")
        except Exception:  # noqa: BLE001, S110
            pass


@pytest.mark.asyncio
async def test_websocket_receive_output(streaming_server):
    """Test receiving terminal output via WebSocket."""
    _server, port = streaming_server

    uri = f"ws://127.0.0.1:{port}"

    async with connect(uri) as websocket:
        # Send command to terminal
        # Note: We can't directly access pty_terminal here, so this is a simplified test

        # Wait for any output
        try:
            message = await asyncio.wait_for(websocket.recv(), timeout=WAIT)
            # Messages are binary frames: 1-byte compression flag + protobuf
            assert isinstance(message, bytes)
            decoded = decode_server_message(message)
            assert decoded["type"]
        except TimeoutError:
            # The server sends the Connected frame unconditionally on accept
            # (server.rs build_connect_message), so a silent window means
            # a real defect, not a race.
            pytest.fail("No output received after connecting")


@pytest.mark.asyncio
async def test_websocket_multiple_clients(streaming_server):
    """Test multiple WebSocket clients connecting simultaneously."""
    _server, port = streaming_server

    uri = f"ws://127.0.0.1:{port}"

    # Connect multiple clients
    clients = []
    try:
        for i in range(3):
            client = await connect(uri)
            clients.append(client)

        # All should be connected
        assert len(clients) == 3
        for client in clients:
            assert client.state.name == "OPEN"

    finally:
        # Close all clients
        for client in clients:
            await client.close()


@pytest.mark.asyncio
async def test_websocket_client_disconnect(streaming_server):
    """Test client disconnect and reconnect."""
    _server, port = streaming_server

    uri = f"ws://127.0.0.1:{port}"

    # Connect
    websocket = await connect(uri)
    assert websocket.state.name == "OPEN"

    # Disconnect
    await websocket.close()
    assert websocket.state.name == "CLOSED"

    # Reconnect
    websocket = await connect(uri)
    assert websocket.state.name == "OPEN"
    await websocket.close()


# Output Broadcasting Tests


@pytest.mark.asyncio
async def test_broadcast_to_all_clients(pty_terminal, streaming_port):
    """Test broadcasting output to all connected clients."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    # Connect two clients
    client1 = await connect(uri)
    client2 = await connect(uri)

    try:
        await read_greeting(client1)
        await read_greeting(client2)
        # Send output through terminal
        test_message = "Hello, World!\n"
        pty_terminal.write_str(test_message)

        # Both clients receive what the shell echoes.
        await read_output(client1, "Hello, World!")
        await read_output(client2, "Hello, World!")

    finally:
        await client1.close()
        await client2.close()
        server.shutdown("test shutdown")


# Configuration and Limits Tests


@pytest.mark.asyncio
async def test_max_clients_limit(pty_terminal, streaming_port):
    """A third client is refused once max_clients are connected."""
    config = StreamingConfig(max_clients=2)
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}", config)
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"
    client1 = await connect(uri)
    client2 = await connect(uri)
    try:
        assert client1.state.name == "OPEN"
        assert client2.state.name == "OPEN"
        wait_for(lambda: server.client_count() == 2)

        # The third handshake must be refused: the server closes the TCP
        # connection during the handshake (EOF before an HTTP response), or
        # closes the stream right after it completes.
        third_refused = False
        try:
            third = await connect(uri)
        except (websockets.exceptions.WebSocketException, EOFError, OSError):
            third_refused = True
        else:
            try:
                await asyncio.wait_for(third.recv(), timeout=WAIT)
            except websockets.exceptions.ConnectionClosed:
                third_refused = True
        assert third_refused, "the third client is refused past max_clients=2"
        assert server.client_count() == 2
    finally:
        await client1.close()
        await client2.close()
        server.shutdown("test shutdown")


@pytest.mark.asyncio
async def test_send_initial_screen_enabled(pty_terminal, streaming_port):
    """Test initial screen sending when enabled."""
    config = StreamingConfig(send_initial_screen=True)
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}", config)
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async with connect(uri) as websocket:
        # The first message is `connected`; with send_initial_screen enabled
        # it carries the screen dump in its initial_screen field
        message = await asyncio.wait_for(websocket.recv(), timeout=WAIT)
        decoded = decode_server_message(message)
        assert decoded["type"] == "connected"
        assert decoded.get("initial_screen")

    server.shutdown("test shutdown")


@pytest.mark.asyncio
async def test_send_initial_screen_disabled(pty_terminal, streaming_port):
    """Test no initial screen when disabled."""
    config = StreamingConfig(send_initial_screen=False)
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}", config)
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async with connect(uri) as websocket:
        # A client always receives the `connected` message; with
        # send_initial_screen disabled it must arrive without screen content
        message = await asyncio.wait_for(websocket.recv(), timeout=WAIT)
        decoded = decode_server_message(message)
        assert decoded["type"] == "connected"
        assert not decoded.get("initial_screen")

    server.shutdown("test shutdown")


# Cell Border Tests

BORDER_FEATURES = "pen,rect,half,center,palette,priority,style,round,outside,radius"


@pytest.mark.asyncio
async def test_cell_border_declaration_round_trips(pty_terminal, streaming_port):
    """The cell_border_support declaration encodes to its feature list."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    decoded = decode_client_message(
        encode_client_message("cell_border_support", features=BORDER_FEATURES)
    )
    assert decoded["type"] == "cell_border_support"
    assert decoded["features"] == BORDER_FEATURES
    assert (
        decode_client_message(
            encode_client_message("cell_border_support", features="")
        )["features"]
        == ""
    )

    server.shutdown("test shutdown")


@pytest.mark.skipif(sys.platform == "win32", reason="types a POSIX printf command")
@pytest.mark.asyncio
async def test_declaring_viewer_receives_border_rows_with_its_refresh(
    pty_terminal, streaming_port
):
    """A viewer that declares cell-border support gets the session's borders with
    its refresh: the application's commands are applied once the declaration
    lands, and the snapshot follows the screen."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"
    async with connect(uri) as websocket:
        message = await asyncio.wait_for(websocket.recv(), timeout=WAIT)
        assert decode_server_message(message)["type"] == "connected"
        await websocket.send(
            encode_client_message("cell_border_support", features=BORDER_FEATURES)
        )

        async def refresh() -> None:
            await websocket.send(encode_client_message("refresh"))
            while decode_server_message(await websocket.recv())["type"] != "refresh":
                pass

        async with asyncio.timeout(WAIT):
            # Client messages are handled in order, so the answer to this
            # refresh means the declaration is in force.
            await refresh()
        # A top edge on row 2, columns 2-5, painted by the shell. The move
        # that follows parks the cursor on an empty row: a shell prints its
        # next prompt wherever the cursor is, and bash would print it over
        # the painted cells (zsh starts a new line instead).
        pty_terminal.write_str(
            "printf "
            "'\\033[2;2H\\033P1+bcell-border;set;3;16;fg;0;0;1;4\\033\\\\\\033[20;1H'"
            "; echo paint''ed\n"
        )
        await read_output(websocket, "painted")
        async with asyncio.timeout(WAIT):
            await refresh()
            # The borders of a refresh follow its screen.
            border_rows = decode_server_message(await websocket.recv())
            assert border_rows["type"] == "cell_borders", border_rows
        assert border_rows.get("rows"), (
            "the declaring viewer receives a border snapshot with rows"
        )
        row = next(r for r in border_rows["rows"] if r["row"] == 1)
        assert [(run["col"], run["len"]) for run in row["runs"]] == [(1, 4)]
        assert border_rows["sets"], "the snapshot defines the border table"
        assert border_rows["sets"][0]["set"]["strokes"][0]["width"] == 16

    server.shutdown("test shutdown")


# Terminal Resizing Tests


@pytest.mark.asyncio
async def test_terminal_resize_notification(pty_terminal, streaming_port):
    """Test terminal resize notifications through WebSocket."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async with connect(uri) as websocket:
        await read_greeting(websocket)
        pty_terminal.resize(100, 30)
        # Announcing a resize is the caller's job.
        server.send_resize(100, 30)

        async with asyncio.timeout(WAIT):
            while True:
                decoded = decode_server_message(await websocket.recv())
                if decoded["type"] == "resize":
                    break
        assert (decoded["cols"], decoded["rows"]) == (100, 30)

    server.shutdown("test shutdown")


# Error Handling Tests


def test_server_bind_error_duplicate_port(pty_terminal, streaming_port):
    """Test error when binding to already-used port."""
    server1 = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server1.start()
    wait_for(lambda: port_open(streaming_port))

    pty_terminal2 = PtyTerminal(80, 24)
    pty_terminal2.spawn_shell()
    server2 = StreamingServer(pty_terminal2, f"127.0.0.1:{streaming_port}")
    with pytest.raises(OSError):
        server2.start()

    assert port_open(streaming_port), "server1 still owns the port"
    with socket.create_connection(("127.0.0.1", streaming_port), timeout=WAIT):
        pass
    server1.shutdown("test shutdown")
    pty_terminal2.kill()


def test_server_operations_after_stop(pty_terminal, streaming_port):
    """Test server operations after stopping."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    server.shutdown("test shutdown")

    # Should report no clients after shutdown
    assert server.client_count() == 0

    # Client count should be 0
    assert server.client_count() == 0


# Performance and Stress Tests


@pytest.mark.asyncio
@pytest.mark.slow
async def test_high_throughput_output(pty_terminal, streaming_port):
    """Test streaming with high-throughput output."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async with connect(uri) as websocket:
        await read_greeting(websocket)
        # Generate lots of output (the 10ms pacing spreads the writes)
        for i in range(50):
            pty_terminal.write_str(f"Line {i}: " + "X" * 70 + "\n")
            await asyncio.sleep(0.01)

        # The guard is that all of it streams, not how fast.
        await read_output(websocket, "Line 49")

    server.shutdown("test shutdown")


@pytest.mark.asyncio
@pytest.mark.slow
async def test_many_clients_sequential(pty_terminal, streaming_port):
    """Test many clients connecting and disconnecting sequentially."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    # Connect and disconnect many clients
    for i in range(20):
        client = await connect(uri)
        assert client.state.name == "OPEN"

        await read_greeting(client)

        await client.close()
        await asyncio.sleep(0.05)

    server.shutdown("test shutdown")


# Integration Tests


@pytest.mark.asyncio
async def test_full_session_workflow(pty_terminal, streaming_port):
    """Test a complete terminal session workflow with streaming."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async with connect(uri) as websocket:
        await read_greeting(websocket)
        # Each command with what only its output shows, not the typed line.
        commands = [
            ("echo 'Hello from' streaming test", "Hello from streaming test"),
            ("pwd; echo pw''d-done", "pwd-done"),
            ("echo Good''bye", "Goodbye"),
        ]

        for cmd, output in commands:
            pty_terminal.write_str(cmd + "\n")
            await read_output(websocket, output)

    server.shutdown("test shutdown")


@pytest.mark.asyncio
async def test_concurrent_read_write(pty_terminal, streaming_port):
    """Test concurrent reading and writing with streaming."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async def write_output():
        """Write output to terminal."""
        for i in range(10):
            pty_terminal.write_str(f"Output {i}\n")
            await asyncio.sleep(0.1)

    async with connect(uri) as websocket:
        await read_greeting(websocket)
        # Run concurrently; the last write reaches the client.
        write_task = asyncio.create_task(write_output())
        await read_output(websocket, "Output 9")
        await write_task

    server.shutdown("test shutdown")


if __name__ == "__main__":
    pytest.main([__file__, "-v", "-m", "not slow"])


def test_shutdown_closes_the_listener(pty_terminal, streaming_port):
    """RC-016: after shutdown() new connections are refused."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    assert port_open(streaming_port)
    server.shutdown("done")
    assert not port_open(streaming_port)


def test_dropping_the_server_closes_the_listener(pty_terminal, streaming_port):
    """RC-016: an undisposed server does not outlive its last reference."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    del server
    assert not port_open(streaming_port)


def test_start_reports_bind_failures(pty_terminal):
    """RC-083: start() raises instead of failing silently."""
    with socket.socket() as taken:
        taken.bind(("127.0.0.1", 0))
        taken.listen()
        addr = f"127.0.0.1:{taken.getsockname()[1]}"
        with pytest.raises(OSError):
            StreamingServer(pty_terminal, addr).start()
    for bad in ("not an address", "127.0.0.1:99999", ""):
        with pytest.raises(OSError):
            StreamingServer(pty_terminal, bad).start()


def test_start_reports_the_bound_port(pty_terminal):
    """RC-083: with port 0, addr names the port that was bound."""
    server = StreamingServer(pty_terminal, "127.0.0.1:0")
    server.start()
    port = int(server.addr.rsplit(":", 1)[1])
    assert port != 0
    assert port_open(port)
    server.shutdown("done")


def test_empty_api_key_is_refused():
    """RC-084: an empty key would admit an empty X-API-Key header."""
    for bad in ("", "  "):
        with pytest.raises(ValueError):
            StreamingConfig(api_key=bad)
        config = StreamingConfig()
        with pytest.raises(ValueError):
            config.api_key = bad


@pytest.mark.parametrize(
    "kind,kwargs",
    [("input", {"dat": "ls"}), ("resize", {"colz": 100}), ("resize", {"cols": 70000})],
)
def test_encode_client_message_rejects_unknown_keywords(kind, kwargs):
    """RC-161."""
    from par_term_emu_core_rust import encode_client_message

    with pytest.raises(ValueError, match=next(iter(kwargs))):
        encode_client_message(kind, **kwargs)


def test_encode_server_message_rejects_oversize():
    """RC-149."""
    from par_term_emu_core_rust import encode_server_message

    with pytest.raises(ValueError):
        encode_server_message("output", data="x" * (10 * 1024 * 1024))


@pytest.mark.skipif(sys.platform == "win32", reason="needs /bin/sh and stty")
@pytest.mark.asyncio
async def test_two_servers_on_one_terminal_both_receive_output(streaming_port):
    """RC-076: a server adds a listener instead of replacing the callback."""
    pty = PtyTerminal(80, 24)
    script = "stty -echo; printf ready; while read x; do echo mark-$x; done"
    pty.spawn("/bin/sh", args=["-c", script])
    assert pty.wait_for_text("ready", timeout=WAIT)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        other_port = sock.getsockname()[1]
    ports = [streaming_port, other_port]
    servers = [StreamingServer(pty, f"127.0.0.1:{port}") for port in ports]

    async def answer(websocket, marker: bytes) -> None:
        while marker not in await websocket.recv():
            pass

    try:
        for server, port in zip(servers, ports, strict=True):
            server.start()
            wait_for(lambda port=port: port_open(port))
        async with (
            connect(f"ws://127.0.0.1:{ports[0]}") as first,
            connect(f"ws://127.0.0.1:{ports[1]}") as second,
        ):
            # Each greeting means that client is subscribed.
            for websocket in (first, second):
                await asyncio.wait_for(websocket.recv(), timeout=WAIT)
            pty.write_str("one\n")
            await asyncio.wait_for(answer(first, b"mark-one"), timeout=WAIT)
            await asyncio.wait_for(answer(second, b"mark-one"), timeout=WAIT)
    finally:
        for server in servers:
            server.shutdown("done")
        pty.kill()


def _input_reaches_a_child_spawned_now(term, server) -> bool:
    """Spawn a child that reports the line it reads and send it one."""
    term.spawn(
        "/bin/sh",
        args=["-c", "stty -echo; printf ready; read x; echo got-$x; sleep 120"],
    )
    assert term.wait_for_text("ready", timeout=WAIT)
    server.send_input(b"hi\n")
    return term.wait_for_text("got-hi", timeout=WAIT)


@pytest.mark.skipif(sys.platform == "win32", reason="uses /bin/sh")
@pytest.mark.parametrize("respawn", [False, True])
def test_server_input_follows_the_terminals_child(respawn):
    """Input reaches a child spawned or respawned after the server was made."""
    with PtyTerminal(80, 24) as term:
        if respawn:
            term.spawn("/bin/sh", args=["-c", "sleep 120"])
        server = StreamingServer(term, "127.0.0.1:0")
        server.start()
        try:
            if respawn:
                term.kill()
            assert _input_reaches_a_child_spawned_now(term, server)
        finally:
            server.shutdown("done")


@pytest.mark.skipif(sys.platform == "win32", reason="uses /bin/sh")
@pytest.mark.asyncio
async def test_invalid_utf8_does_not_hold_back_later_output():
    """A byte that is never UTF-8 is replaced, and what follows still arrives."""
    with PtyTerminal(80, 24) as term:
        server = StreamingServer(term, "127.0.0.1:0")
        server.start()
        try:
            async with connect(f"ws://{server.addr}") as client:
                await asyncio.wait_for(client.recv(), WAIT)  # greeting
                term.spawn(
                    "/bin/sh",
                    args=["-c", "printf 'BEFORE\\377AFTER-PROMPT> '; sleep 120"],
                )
                seen = ""
                async with asyncio.timeout(WAIT):
                    while "AFTER-PROMPT> " not in seen:
                        message = decode_server_message(await client.recv())
                        if message["type"] == "output":
                            seen += message["data"]
                assert "BEFORE\ufffdAFTER" in seen
        finally:
            server.shutdown("done")


@pytest.mark.skipif(not hasattr(os, "fork"), reason="uses os.fork")
@pytest.mark.parametrize("leave", ["shutdown", "drop"])
def test_forked_child_can_exit_holding_a_server(leave):
    """A forked child does not wait on the parent's server threads."""
    server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    server.start()
    pid = os.fork()
    if pid == 0:
        if leave == "shutdown":
            server.shutdown("child")
        else:
            del server
        os._exit(0)
    done, status = 0, 0
    deadline = time.monotonic() + WAIT
    while not done and time.monotonic() < deadline:
        done, status = os.waitpid(pid, os.WNOHANG)
        time.sleep(0.01)
    if not done:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    server.shutdown("done")
    assert done, "the forked child hung"
    assert status == 0


@pytest.mark.skipif(not hasattr(os, "fork"), reason="needs fork")
@pytest.mark.filterwarnings("ignore:.*fork.*:DeprecationWarning")
def test_server_start_in_a_forked_child_is_refused(pty_terminal, streaming_port):
    """The runtime threads stay in the parent, so a child must not bind."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    pid = os.fork()
    if pid == 0:
        code = 1
        try:
            server.start()
        except RuntimeError as error:
            if "process" in str(error) and not port_open(streaming_port):
                code = 0
        finally:
            os._exit(code)
    deadline = time.monotonic() + WAIT
    done, status = os.waitpid(pid, os.WNOHANG)
    while not done and time.monotonic() < deadline:
        time.sleep(0.01)
        done, status = os.waitpid(pid, os.WNOHANG)
    if not done:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    assert done and os.waitstatus_to_exitcode(status) == 0

    # The parent's server is unaffected.
    server.start()
    assert wait_for(lambda: port_open(streaming_port))
    server.shutdown("test shutdown")


@pytest.mark.asyncio
async def test_viewer_gets_the_colors_set_on_the_terminal(
    pty_terminal, streaming_server
):
    """Colors configured after the server exists reach a viewer as its theme."""
    _server, port = streaming_server
    pty_terminal.set_default_bg(1, 2, 3)
    pty_terminal.set_default_fg(4, 5, 6)
    pty_terminal.set_ansi_palette_color(1, 7, 8, 9)
    async with connect(f"ws://127.0.0.1:{port}") as websocket:
        theme = (await read_greeting(websocket))["theme"]
    assert theme["name"] == "terminal"
    assert tuple(theme["background"]) == (1, 2, 3)
    assert tuple(theme["foreground"]) == (4, 5, 6)
    assert tuple(theme["normal"][1]) == (7, 8, 9)
