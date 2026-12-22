# @smlight/zerostack-adapter

[zigbee-herdsman](https://github.com/Koenkk/zigbee-herdsman) (`^11.2.0`) adapter for SMLIGHT ZeroStack coordinator firmware, backed by a prebuilt Rust Node-API addon.

## Install

Install alongside your host's `zigbee-herdsman`:

```sh
npm install @smlight/zerostack-adapter
```

- **Node.js:** `^22.2.0 || ^24 || <=26.2`
- **Prebuilt binaries:** `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`, `linux-arm-gnueabihf`, `linux-arm-musleabihf`, `linux-riscv64-gnu`, `darwin-arm64`, `darwin-x64`, `win32-x64-msvc`, `win32-arm64-msvc`.

## Usage

### Register hook (Zigbee2MQTT / zigbee-herdsman)

Prefix your coordinator port with `zs:` and load the register hook before startup so `zs:` paths route to `ZsAdapter` while all other ports stay unchanged:

```yaml
serial:
  adapter: zstack
  port: zs:serial:/dev/ttyUSB0 # or zs:tcp://192.0.2.1:6638
```

```sh
NODE_OPTIONS="--import @smlight/zerostack-adapter/register" node index.js
```

For containerized Zigbee2MQTT, mount the package into `/app/node_modules/@smlight/zerostack-adapter` and set `NODE_OPTIONS="--import @smlight/zerostack-adapter/register"`.

### Native `adapter: "zerostack"` (proposed upstream)

Native optional `adapter: "zerostack"` support in `zigbee-herdsman` is proposed upstream and not yet merged. Once merged, set `adapter: "zerostack"` with a serial `/dev/...` / `COMn` path or `tcp://host:port` without `--import`; until then, use the register hook above or `createZeroStackAdapter` directly with `zigbee-herdsman ^11.2.0`.

### CC USB dongle startup

On serial ports identified by USB product name as SMLIGHT SLZB-07p7 or SLZB-07p10, startup recovery is automatic. The adapter tries three SYS_PING probes 350 ms apart to allow for auto-baud. If all three time out, it deasserts DTR followed by RTS once and continues probing before normal negotiation. The entire probe is limited to ten seconds or the remaining open deadline, whichever is shorter.

If USB product information is unavailable, set `ZS_CC_STARTUP=1` for compatible hardware. Set `ZS_CC_STARTUP=0` to disable detection and recovery. TCP and RTS/CTS connections skip the probe.

## Protocol Extensions & Telemetry

See [docs/ZEROSTACK_EXTENSIONS.md](docs/ZEROSTACK_EXTENSIONS.md) for the wire specification of ZeroStack's opt-in host extensions (`SYS_ZS_CAPS`, extended `AF_DATA_CONFIRM`, `AF_INCOMING_MSG_ZS` with microsecond `timestamp` trailer, `SYS_ZS_DUP_STATS`, `SYS_ZS_TOPOLOGY_DUMP`, and fast backup/restore).

## Building from source

Requires Node.js and the Rust toolchain declared in [rust-toolchain.toml](rust-toolchain.toml):

```sh
npm run build
```

## License

[MIT](LICENSE)

Prebuilt native addons link the unmodified `serialport` crate (`4.10.1`, [Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/), source at <https://github.com/serialport/serialport-rs>).
