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
| 0x8F02 | `OP_REQ_SESSION` (extension, section 5) |
| 0x0F02 | `OP_REP_SESSION` (extension, section 5) |
| 0x8F03 | `OP_REQ_PAIR` (extension, section 5) |
| 0x0F03 | `OP_REP_PAIR` (extension, section 5) |
| 0x8F01, 0x0F01 | encryption of AnyPlug up to 0.5, unauthenticated; always refused with status 1 |

| Status | Name          | Sent by the AnyPlug server when                         |
|--------|---------------|---------------------------------------------------------|
| 0      | `ST_OK`       | success                                                 |
| 1      | `ST_NA`       | the client is not paired (section 5), or no pairing code is active |
| 2      | `ST_DEV_BUSY` | another client still uses the device after 2 seconds, or a local program does |
| 3      | `ST_DEV_ERR`  | the device could not be opened or claimed               |
| 4      | `ST_NODEV`    | no such device, or the allowlist hides it               |
| 5      | `ST_ERROR`    | the pairing code is wrong                               |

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
  URBs fail with `-ENOMEM`. On Linux and Windows servers, control transfers over
  4096 bytes fail with `-EINVAL`, a limit of libusb.
- When a connection ends, all URBs are cancelled, the interfaces released, and
  the original drivers reattached before the device can be imported again.

## 5. Pairing and sessions (AnyPlug extension)

The kernel's `usbip` tool does not support this. A server answers requests of
sections 2 to 4 that arrive outside a session with status 1, unless it runs
with `--allow-unpaired`. The reasons for the design are in
[ADR 0007](docs/adr/0007-pairing.md).

Every installation has a permanent X25519 key pair, its identity. Pairing makes
two installations remember each other's public key; a session proves both keys
and encrypts what follows. Both use the
[Noise Protocol Framework](https://noiseprotocol.org/noise.html), revision 34:

| | Noise protocol name | Request, reply |
|---|---|---|
| Session | `Noise_XX_25519_AESGCM_SHA256` | 0x8F02, 0x0F02 |
| Pairing | `Noise_XXpsk3_25519_AESGCM_SHA256` | 0x8F03, 0x0F03 |

The client is the initiator, the static keys are the identities. The prologue
is the 16 ASCII bytes `AnyPlug USB/IP 1` followed by the 8 bytes of the
client's request header.

### 5.1 Handshake

It takes the place of the first request on a connection. `len` is 2 bytes, big
endian, and counts the Noise message after it, at most 1024 bytes.

```
client -> server   op_common(request, status 0)   len   message 1 (e)
server -> client   op_common(reply, status)                             then, if status is 0:
                                                  len   message 2 (e, ee, s, es)
client -> server                                  len   message 3 (s, se [, psk] + payload)
```

Messages 1 and 2 have an empty payload, except that Noise adds a tag to it. They
are 32 and 96 bytes long in a session, and 48 and 96 bytes in pairing, where
Noise encrypts the first payload as well. The client must check the server's
static key from message 2 before it sends message 3, which reveals its own.

### 5.2 Records

After the handshake, each direction has the key that Noise's `Split()` gives it
(the first one for client to server). Data is sent as records:

```
len (2, big endian)   ciphertext (len - 16)   tag (16)
```

- AES-256-GCM without associated data.
- The nonce is 4 zero bytes and a 64-bit big-endian counter, as Noise specifies
  for AESGCM. It starts at 0 for each direction, grows by one per record, and is
  not sent. Replayed, reordered or missing records therefore fail; the receiver
  closes the connection.
- 1 to 65519 bytes of plaintext. A record without plaintext is an error.
- The plaintexts of all records in one direction form a byte stream. Records
  need not align with messages. In the URB phase a sender should put header and
  data of an URB into one record, and one write.
- There is no closing record. The end of the connection inside a URB is an
  error, and between URBs it is not proven to come from the peer.

### 5.3 Session

The payload of message 3 is one byte, the mode:

| Mode | Meaning |
|---|---|
| 0 | everything is sent in records |
| 1 | authenticated only: after a successful `OP_REP_IMPORT`, itself in records, both directions continue with plain URBs as in section 3 |

The first record of the server holds one byte, the verdict. Any but 0 ends the
connection:

| Verdict | Meaning |
|---|---|
| 0 | accepted |
| 1 | this client is not paired |
| 2 | the server does not offer mode 1 (`--allow-plaintext`) |

Then the operation phase of section 2 follows, in records.

**Mode 1 protects the import, not the device.** Both sides know whom they
connected to and that the bus ID was not altered. After that, somebody on the
path can read and change the USB traffic or take over the connection. It exists
for networks that authenticate and encrypt by themselves, such as Tailscale.

A client that wants mode 0 must not fall back to an unprotected connection
because a server refuses the session: an attacker can produce that reply.
AnyPlug's client never does so at an address where it has met a paired server.

### 5.4 Pairing

A server refuses `OP_REQ_PAIR` with status 1 while no code is active. The
payload of message 3 is the client's name (UTF-8, for display only). Then:

```
server -> client   op_common(OP_REP_PAIR, status 0)   one record: the server's name (UTF-8)
server -> client   op_common(OP_REP_PAIR, status 5)   wrong code
```

The client may remember the server only after it has decrypted that record,
which proves that the server knows the code too. The status is not protected,
so somebody on the path can make pairing fail, but not succeed.

The code is 12 symbols of Crockford's base 32 alphabet
(`0123456789ABCDEFGHJKMNPQRSTVWXYZ`), 60 random bits, shown as
`7K2M-Q9XD-4HVT`. To read input: remove spaces and hyphens, change it to upper
case, `O` to `0`, `I` and `L` to `1`. The PSK is

```
PBKDF2-HMAC-SHA256(password = the 12 symbols in ASCII, salt = "AnyPlug pairing 1",
                   iterations = 100000, length = 32)
```

Test vector: `7K2M-Q9XD-4HVT` gives
`449e5ee70aa8eb1a707b07e082e27ad33e6360d39f13ddbf03a2e162ff15354d`.

A code works once, for 5 minutes unless the user chose another time (at most
60), and not after 5 wrong attempts from any client together.

### 5.5 Implementing it on Android

AES-GCM, HMAC-SHA256, SHA-256 and PBKDF2 (`PBKDF2WithHmacSHA256`) are part of
the platform from API 26. X25519 is missing on
older versions; BouncyCastle and Tink provide it. The other way is to call `usbip_core::secure` through the
existing JNI crate, which avoids a second implementation of Noise.
