# USB/IP Protocol

The wire format AnyPlug speaks. Sections 1 to 4 are the Linux kernel's USB/IP
protocol, version 1.1.1 (`Documentation/usb/usbip_protocol.rst`), without
changes, so the kernel's own `usbip` tools and drivers interoperate with it.
Section 5 is an AnyPlug extension.

The implementation is in `shared/usbip-core`: `protocol.rs` (operations),
`urb.rs` and `wire.rs` (URBs), `secure.rs` (encryption).
`tests/golden_vectors.rs` pins every message to exact bytes.

## 1. Connection

TCP, port 3240. See [PORTS.md](docs/api/PORTS.md) for the other ports.

A connection starts in the **operation phase**, in which the client sends one
request:

- `OP_REQ_DEVLIST`: the server replies and closes the connection.
- `OP_REQ_IMPORT`: on success the connection enters the **URB phase** and stays
  there until either side closes it. On failure the server closes it.

All integers are big-endian. The contents of USB transfers, including the
`setup` packet, are passed through unchanged and are therefore little-endian.

## 2. Operation phase

### 2.1 Common header (`op_common`, 8 bytes)

| Offset | Size | Field     | Value                                    |
|--------|------|-----------|------------------------------------------|
| 0x00   | 2    | `version` | 0x0111                                   |
| 0x02   | 2    | `code`    | see below                                |
| 0x04   | 4    | `status`  | 0 in requests, result code in replies    |

| Code   | Name             |
|--------|------------------|
| 0x8005 | `OP_REQ_DEVLIST` |
| 0x0005 | `OP_REP_DEVLIST` |
| 0x8003 | `OP_REQ_IMPORT`  |
| 0x0003 | `OP_REP_IMPORT`  |
| 0x8F01 | `OP_REQ_SECURE` (extension, section 5) |
| 0x0F01 | `OP_REP_SECURE` (extension, section 5) |

| Status | Name          | Sent by the AnyPlug server when                         |
|--------|---------------|---------------------------------------------------------|
| 0      | `ST_OK`       | success                                                 |
| 1      | `ST_NA`       | the server only accepts encrypted clients               |
| 2      | `ST_DEV_BUSY` | another client or a local program uses the device       |
| 3      | `ST_DEV_ERR`  | the device could not be opened or claimed               |
| 4      | `ST_NODEV`    | no such device, or the allowlist hides it               |
| 5      | `ST_ERROR`    | never                                                   |

### 2.2 Device record (312 bytes)

| Offset | Size | Field                 | Notes                                        |
|--------|------|-----------------------|----------------------------------------------|
| 0x000  | 256  | `path`                | sysfs path, NUL-padded                       |
| 0x100  | 32   | `busid`               | such as `1-1.2`, NUL-padded                  |
| 0x120  | 4    | `busnum`              |                                              |
| 0x124  | 4    | `devnum`              |                                              |
| 0x128  | 4    | `speed`               | 1 low, 2 full, 3 high, 5 super, 6 super-plus |
| 0x12C  | 2    | `idVendor`            |                                              |
| 0x12E  | 2    | `idProduct`           |                                              |
| 0x130  | 2    | `bcdDevice`           |                                              |
| 0x132  | 1    | `bDeviceClass`        |                                              |
| 0x133  | 1    | `bDeviceSubClass`     |                                              |
| 0x134  | 1    | `bDeviceProtocol`     |                                              |
| 0x135  | 1    | `bConfigurationValue` |                                              |
| 0x136  | 1    | `bNumConfigurations`  |                                              |
| 0x137  | 1    | `bNumInterfaces`      |                                              |

`speed` uses the kernel's `enum usb_device_speed`. libusb numbers the last two
4 and 5, so its values must not be sent as they are.

### 2.3 Messages

| Message          | After the common header                                         |
|------------------|----------------------------------------------------------------|
| `OP_REQ_DEVLIST` | nothing                                                        |
| `OP_REP_DEVLIST` | on status 0: device count (4 bytes), then for each device its record followed by `bNumInterfaces` interface records |
| `OP_REQ_IMPORT`  | `busid` (32 bytes, NUL-padded)                                 |
| `OP_REP_IMPORT`  | on status 0: one device record                                 |

An interface record has 4 bytes: class, subclass, protocol, and a zero.

`OP_REP_IMPORT` contains neither interface records nor descriptors. The
importing host reads descriptors from the device with control transfers.

## 3. URB phase

Every message starts with a 48-byte header. There is no `op_common` and no
length prefix.

### 3.1 Common part of the header (20 bytes)

| Offset | Size | Field       | Notes                                             |
|--------|------|-------------|---------------------------------------------------|
| 0x00   | 4    | `command`   | see below                                         |
| 0x04   | 4    | `seqnum`    | chosen by the client; replies repeat it           |
| 0x08   | 4    | `devid`     | `busnum << 16 \| devnum`; 0 in replies            |
| 0x0C   | 4    | `direction` | 0 OUT, 1 IN; 0 in replies                         |
| 0x10   | 4    | `ep`        | endpoint number 0 to 15, without the direction bit; 0 in replies |

| Command | Name               | Direction        |
|---------|--------------------|------------------|
| 1       | `USBIP_CMD_SUBMIT` | client to server |
| 2       | `USBIP_CMD_UNLINK` | client to server |
| 3       | `USBIP_RET_SUBMIT` | server to client |
| 4       | `USBIP_RET_UNLINK` | server to client |

### 3.2 `USBIP_CMD_SUBMIT`

| Offset | Size | Field                    | Notes                                  |
|--------|------|--------------------------|----------------------------------------|
| 0x14   | 4    | `transfer_flags`         | kernel `URB_*` flags                   |
| 0x18   | 4    | `transfer_buffer_length` |                                        |
| 0x1C   | 4    | `start_frame`            | isochronous only                       |
| 0x20   | 4    | `number_of_packets`      | 0 or 0xFFFFFFFF if not isochronous     |
| 0x24   | 4    | `interval`               |                                        |
| 0x28   | 8    | `setup`                  | setup packet, zero if not control      |

Followed by `transfer_buffer_length` bytes for OUT transfers, then by
`number_of_packets` packet descriptors for isochronous ones.

### 3.3 `USBIP_RET_SUBMIT`

| Offset | Size | Field               | Notes                                  |
|--------|------|---------------------|----------------------------------------|
| 0x14   | 4    | `status`            | 0 or a negative Linux errno            |
| 0x18   | 4    | `actual_length`     |                                        |
| 0x1C   | 4    | `start_frame`       |                                        |
| 0x20   | 4    | `number_of_packets` |                                        |
| 0x24   | 4    | `error_count`       | failed isochronous packets             |
| 0x28   | 8    | padding             |                                        |

Followed by `actual_length` bytes for IN transfers, then by the packet
descriptors for isochronous ones. The message does not say whether the transfer
was IN or OUT: a client must remember that for each `seqnum`.

### 3.4 Isochronous packet descriptor (16 bytes)

`offset`, `length`, `actual_length`, `status`, 4 bytes each. In the data of an
IN reply only the bytes actually received are sent, without gaps; `offset`
says where they belong in the buffer.

### 3.5 `USBIP_CMD_UNLINK` and `USBIP_RET_UNLINK`

`CMD_UNLINK` has the `seqnum` of the URB to cancel at offset 0x14,
`RET_UNLINK` a `status` at the same place. Both are padded to 48 bytes. The
`seqnum` in the common part is that of the unlink itself.

- If the URB was cancelled, the server sends only `RET_UNLINK` with status
  -104 (`-ECONNRESET`), and no `RET_SUBMIT`.
- If the URB finished first, the server sends its `RET_SUBMIT` and **then**
  `RET_UNLINK` with status 0. The Linux client drops the connection if they
  arrive the other way round.

### 3.6 Status values

| Status | Errno         | Meaning                                    |
|--------|---------------|--------------------------------------------|
| 0      |               | success                                    |
| -2     | `ENOENT`      | no such endpoint                           |
| -12    | `ENOMEM`      | too much data in flight                    |
| -19    | `ENODEV`      | device is gone; the session ends           |
| -22    | `EINVAL`      | malformed request                          |
| -32    | `EPIPE`       | endpoint stalled                           |
| -71    | `EPROTO`      | bus error                                  |
| -75    | `EOVERFLOW`   | device sent more than was asked for        |
| -104   | `ECONNRESET`  | cancelled                                  |
| -108   | `ESHUTDOWN`   | session is being closed                    |
| -121   | `EREMOTEIO`   | short read with `URB_SHORT_NOT_OK`         |

## 4. Server behaviour

- URBs are submitted to the device as they arrive and complete in any order. An
  idle endpoint does not hold up the others, and there is no timeout: a pending
  IN transfer waits for data, an unlink, or the end of the connection.
- These control requests are carried out through the operating system, so that
  it stays in step with the device: `SET_CONFIGURATION`, `SET_INTERFACE`, and
  `CLEAR_FEATURE(ENDPOINT_HALT)`. `SET_ADDRESS` succeeds without effect.
- Limits: 16 MiB per transfer and 1024 isochronous packets, beyond which the
  connection is closed; 64 MiB and 4096 URBs in flight per client, beyond which
  URBs fail with `-ENOMEM`.
- When a connection ends, all URBs are cancelled, the interfaces released, and
  the original drivers reattached before the device can be imported again.

## 5. Encryption (AnyPlug extension)

The kernel's `usbip` tool does not support this. A client that wants encryption
starts the connection with it, before any other request:

```
client -> server   op_common(OP_REQ_SECURE)            X25519 public key (32)
server -> client   op_common(OP_REP_SECURE, status 0)  X25519 public key (32)
```

Everything after that, in both directions, is sent as records:

```
length (4)   ciphertext (length - 16)   tag (16)
```

`length` counts the ciphertext and the tag. The plaintext of all records, put
together, is the ordinary protocol of sections 2 to 4; records need not align
with messages. A record holds at most 64 KiB of plaintext.

- **Keys**: ephemeral X25519, then HKDF-SHA256 over the shared secret and both
  public keys. Each direction has its own AES-256-GCM key.
- **Nonces**: a 64-bit counter per direction, starting at zero and never sent.
  Neither key is ever used twice with the same nonce, and replayed, reordered
  or missing records fail authentication.
- The length field is authenticated as associated data.

A server started with `--encrypt` refuses unencrypted requests with status 1.
Without it, clients may still choose encryption.

**The key exchange is not authenticated.** It protects against eavesdropping,
but an attacker who can modify traffic can sit in the middle unnoticed. Device
pairing, which would close this gap, does not exist yet. On untrusted networks
use a VPN or a similar authenticated channel.

Compression is not implemented.
