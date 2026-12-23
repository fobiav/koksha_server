# The Koksha protocol

Protocol version: **0** (a draft: it changes without backward compatibility until the first stable release).

This specification describes how Koksha clients and servers talk to each other. The code (`crates/proto`) follows it; when they differ, the wrong one is fixed, and both sides always end up the same.

| File | About |
| --- | --- |
| [00-overview.md](00-overview.md) | The big picture, terms, principles |
| [01-identity.md](01-identity.md) | Identity, keys, addresses, identifiers |
| [02-discovery.md](02-discovery.md) | Finding a server: `.well-known`, the list of servers |
| [03-client-api.md](03-client-api.md) | The client ↔ server API: account, chats, messages, events |
| [04-federation.md](04-federation.md) | The server ↔ server API: signatures, delivery, groups |
| [05-e2ee.md](05-e2ee.md) | End-to-end encryption |
| [06-conventions.md](06-conventions.md) | Common rules: JSON, errors, time, limits, versions |
| [07-calls.md](07-calls.md) | Calls: LiveKit, call state, encryption |
| [08-install.md](08-install.md) | Installing a server from the app over SSH: the script, its variables and progress |
| [09-migration.md](09-migration.md) | Recovery phrase, backup server, moving an account |
| [10-pc-host.md](10-pc-host.md) | A server on your own PC: embedded server, UPnP, relay, invite link |

The words **MUST**, **MUST NOT**, **SHOULD** and **MAY** are used in the sense of RFC 2119.

## Outside of version 0

User directories and push notifications. Each will come as a separate change of the specification.
