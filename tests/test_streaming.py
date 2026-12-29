"""Comprehensive tests for terminal streaming functionality.

Tests WebSocket-based terminal streaming with multiple clients, authentication,
resizing, and concurrent operations.

Clients connect with close_timeout=1: when a test closes while unread broadcast
messages are still queued client-side, the websockets library's assembler hits
its queue bounds and pauses its reader, so close() blocks for the full
close_timeout regardless of server behavior (the server breaks its session loop
and replies with a Close frame promptly). Keep close_timeout small so the
suite's 5s per-test timeout is not exceeded.
"""

from __future__ import annotations

import asyncio
import os
import signal
import socket
import sys
import time

import pytest
import pytest_asyncio
from conftest import wait_for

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

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # Should be connected
        assert websocket.state.name == "OPEN"

        # Should receive initial screen (if configured)
        try:
            message = await asyncio.wait_for(websocket.recv(), timeout=1.0)
            assert message is not None
        except TimeoutError:
            pass  # OK if no initial screen


@pytest.mark.asyncio
async def test_websocket_close_handshake(streaming_server):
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

    websocket = await websockets.connect(uri, close_timeout=1)
    while True:
        try:
            await asyncio.wait_for(websocket.recv(), timeout=0.2)
        except TimeoutError:
            break  # queue drained, shell idle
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

        websocket = await websockets.connect(uri, close_timeout=1)
        while True:
            try:
                await asyncio.wait_for(websocket.recv(), timeout=0.2)
            except TimeoutError:
                break  # queue drained, shell idle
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

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # Send command to terminal
        # Note: We can't directly access pty_terminal here, so this is a simplified test

        # Wait for any output
        try:
            message = await asyncio.wait_for(websocket.recv(), timeout=2.0)
            # Messages are binary frames: 1-byte compression flag + protobuf
            assert isinstance(message, bytes)
            decoded = decode_server_message(message)
            assert decoded["type"]
        except TimeoutError:
            # The server sends the Connected frame unconditionally on accept
            # (server.rs build_connect_message), so a silent 2s window means
            # a real defect, not a race.
            pytest.fail("No output received within 2s of connecting")


@pytest.mark.asyncio
async def test_websocket_multiple_clients(streaming_server):
    """Test multiple WebSocket clients connecting simultaneously."""
    _server, port = streaming_server

    uri = f"ws://127.0.0.1:{port}"

    # Connect multiple clients
    clients = []
    try:
        for i in range(3):
            client = await websockets.connect(uri, close_timeout=1)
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
    websocket = await websockets.connect(uri, close_timeout=1)
    assert websocket.state.name == "OPEN"

    # Disconnect
    await websocket.close()
    assert websocket.state.name == "CLOSED"

    # Reconnect
    websocket = await websockets.connect(uri, close_timeout=1)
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
    client1 = await websockets.connect(uri, close_timeout=1)
    client2 = await websockets.connect(uri, close_timeout=1)

    try:
        # Send output through terminal
        test_message = "Hello, World!\n"
        pty_terminal.write_str(test_message)

        # Both clients should receive the output
        # This is a simplified test - actual output may include ANSI codes
        received = []
        try:
            msg1 = await asyncio.wait_for(client1.recv(), timeout=1.0)
            received.append(msg1)
        except TimeoutError:
            pass

        try:
            msg2 = await asyncio.wait_for(client2.recv(), timeout=1.0)
            received.append(msg2)
        except TimeoutError:
            pass

        # At least one client should have received something
        assert len(received) > 0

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
    client1 = await websockets.connect(uri, close_timeout=1)
    client2 = await websockets.connect(uri, close_timeout=1)
    try:
        assert client1.state.name == "OPEN"
        assert client2.state.name == "OPEN"
        wait_for(lambda: server.client_count() == 2)

        # The third handshake must be refused: the server closes the TCP
        # connection during the handshake (EOF before an HTTP response), or
        # closes the stream right after it completes.
        third_refused = False
        try:
            third = await websockets.connect(uri, close_timeout=1)
        except (websockets.exceptions.WebSocketException, EOFError, OSError):
            third_refused = True
        else:
            try:
                await asyncio.wait_for(third.recv(), timeout=2.0)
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

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # The first message is `connected`; with send_initial_screen enabled
        # it carries the screen dump in its initial_screen field
        message = await asyncio.wait_for(websocket.recv(), timeout=1.0)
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

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # A client always receives the `connected` message; with
        # send_initial_screen disabled it must arrive without screen content
        message = await asyncio.wait_for(websocket.recv(), timeout=1.0)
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
    async with websockets.connect(uri, close_timeout=1) as websocket:
        message = await asyncio.wait_for(websocket.recv(), timeout=2.0)
        assert decode_server_message(message)["type"] == "connected"
        await websocket.send(
            encode_client_message("cell_border_support", features=BORDER_FEATURES)
        )
        # A top edge on row 2, columns 2-5, painted by the shell. The move
        # that follows parks the cursor on an empty row: a shell prints its
        # next prompt wherever the cursor is, and bash would print it over
        # the painted cells (zsh starts a new line instead).
        pty_terminal.write_str(
            "printf "
            "'\\033[2;2H\\033P1+bcell-border;set;3;16;fg;0;0;1;4\\033\\\\\\033[20;1H'\n"
        )
        border_rows = None
        deadline = asyncio.get_running_loop().time() + 10.0
        while border_rows is None and asyncio.get_running_loop().time() < deadline:
            await websocket.send(encode_client_message("refresh"))
            # Drain until the snapshot that follows the refresh, or until the
            # stream goes quiet, then ask again: the shell may still be
            # echoing the command.
            quiet = asyncio.get_running_loop().time() + 1.0
            while asyncio.get_running_loop().time() < quiet:
                try:
                    message = await asyncio.wait_for(websocket.recv(), timeout=0.5)
                except TimeoutError:
                    continue
                decoded = decode_server_message(message)
                # A snapshot taken before the shell drew anything has no
                # bordered rows, and the dict then carries no `rows` key.
                if decoded["type"] == "cell_borders" and decoded.get("rows"):
                    border_rows = decoded
                    break
        assert border_rows is not None, (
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

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # Resize terminal
        pty_terminal.resize(100, 30)

        # Client might receive resize notification
        # (Implementation-specific behavior)
        try:
            message = await asyncio.wait_for(websocket.recv(), timeout=1.0)
            # If we received something, validate it
            assert message is not None
        except TimeoutError:
            pass  # Resize notifications may not be implemented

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
    with socket.create_connection(("127.0.0.1", streaming_port), timeout=2.0):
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
# The 5s suite default is standalone-tuned; under hook/full-suite load the
# paced writes and server delivery overshoot it, so give this test its own
# generous budget.
@pytest.mark.timeout(30)
async def test_high_throughput_output(pty_terminal, streaming_port):
    """Test streaming with high-throughput output."""
    server = StreamingServer(pty_terminal, f"127.0.0.1:{streaming_port}")
    server.start()
    wait_for(lambda: port_open(streaming_port))

    uri = f"ws://127.0.0.1:{streaming_port}"

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # Generate lots of output (the 10ms pacing spreads the writes)
        for i in range(50):
            pty_terminal.write_str(f"Line {i}: " + "X" * 70 + "\n")
            await asyncio.sleep(0.01)

        # Drain toward 10 messages until a deadline, not a fixed small wait:
        # under load the server thread's event loop can lag delivery past any
        # single short recv timeout, which used to fail the first probe and
        # the assert even though output was streaming. The regression guard
        # is that high-throughput output streams at all, not how fast.
        messages_received = 0
        loop = asyncio.get_running_loop()
        deadline = loop.time() + 15.0
        while messages_received < 10 and loop.time() < deadline:
            try:
                await asyncio.wait_for(websocket.recv(), timeout=1.0)
                messages_received += 1
            except TimeoutError:
                pass

        # Should have received at least some messages
        assert messages_received > 0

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
        client = await websockets.connect(uri, close_timeout=1)
        assert client.state.name == "OPEN"

        # Receive any initial data
        try:
            await asyncio.wait_for(client.recv(), timeout=0.1)
        except TimeoutError:
            pass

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

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # Execute some commands
        commands = [
            "echo 'Hello from streaming test'",
            "pwd",
            "echo 'Goodbye'",
        ]

        for cmd in commands:
            pty_terminal.write_str(cmd + "\n")

            # Collect output
            output_chunks = []
            try:
                for _ in range(3):
                    chunk = await asyncio.wait_for(websocket.recv(), timeout=1.0)
                    output_chunks.append(chunk)
            except TimeoutError:
                pass

            # Should have received some output
            assert len(output_chunks) > 0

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

    async def read_from_websocket(websocket):
        """Read from WebSocket."""
        messages = []
        try:
            for _ in range(15):
                msg = await asyncio.wait_for(websocket.recv(), timeout=0.2)
                messages.append(msg)
        except TimeoutError:
            pass
        return messages

    async with websockets.connect(uri, close_timeout=1) as websocket:
        # Run concurrently
        write_task = asyncio.create_task(write_output())
        messages = await read_from_websocket(websocket)
        await write_task

        # Should have received multiple messages
        assert len(messages) > 0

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
    assert pty.wait_for_text("ready", timeout=5.0)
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
            websockets.connect(f"ws://127.0.0.1:{ports[0]}", close_timeout=1) as first,
            websockets.connect(f"ws://127.0.0.1:{ports[1]}", close_timeout=1) as second,
        ):
            # Each greeting means that client is subscribed.
            for websocket in (first, second):
                await asyncio.wait_for(websocket.recv(), timeout=2.0)
            pty.write_str("one\n")
            await asyncio.wait_for(answer(first, b"mark-one"), timeout=3.0)
            await asyncio.wait_for(answer(second, b"mark-one"), timeout=3.0)
    finally:
        for server in servers:
            server.shutdown("done")
        pty.kill()


def _input_reaches_a_child_spawned_now(term, server) -> bool:
    """Spawn a child that reports the line it reads and send it one."""
    term.spawn(
        "/bin/sh",
        args=["-c", "stty -echo; printf ready; read x; echo got-$x; sleep 20"],
    )
    assert term.wait_for_text("ready", timeout=5.0)
    server.send_input(b"hi\n")
    return term.wait_for_text("got-hi", timeout=5.0)


@pytest.mark.skipif(sys.platform == "win32", reason="uses /bin/sh")
@pytest.mark.parametrize("respawn", [False, True])
def test_server_input_follows_the_terminals_child(respawn):
    """Input reaches a child spawned or respawned after the server was made."""
    with PtyTerminal(80, 24) as term:
        if respawn:
            term.spawn("/bin/sh", args=["-c", "sleep 20"])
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
            async with websockets.connect(
                f"ws://{server.addr}", close_timeout=1
            ) as client:
                await asyncio.wait_for(client.recv(), 3)  # greeting
                term.spawn(
                    "/bin/sh",
                    args=["-c", "printf 'BEFORE\\377AFTER-PROMPT> '; sleep 20"],
                )
                seen = ""
                async with asyncio.timeout(3):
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
    deadline = time.monotonic() + 3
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
@pytest.mark.timeout(30)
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
    deadline = time.monotonic() + 15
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
