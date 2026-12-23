# 0. Overview

## Parties

- **User**: a person with an account. Has an address `name@domain` and an identity key.
- **Device**: one instance of a user's client (Windows, Android…). Each has its own encryption keys.
- **Home server**: the server where the user is registered. The client talks **only** to it.
- **Remote server**: any other server. The home server talks to it over federation.
- **Room**: any chat: a direct chat, a group, Saved messages. Every room has an **owning server**, the server of its creator.

```
 Client A ──HTTPS/WS──► Server a.example ◄──federation──► Server b.example ◄──HTTPS/WS── Client B
```

## Principles

1. **No center.** No server is required for the network to work. A server is found by its domain (DNS).
2. **A client knows one server.** Everything about other servers is done by the home server. The client needs no direct connections to them.
3. **A room is run by its owner.** The owning server defines the order of messages, the members and the rights. Other servers keep copies and forward their users' actions to the owner. Direct chats are an exception, see below.
4. **Direct chats live on both servers.** A chat of two people from different servers is stored on both, like email; losing one server does not destroy the conversation.
5. **The content of direct chats and groups is end-to-end encrypted.** Servers see metadata (who, to whom, when, the size), but not text or files.
6. **Identity is a key, not a server.** The address can change when moving, the identity key stays; contacts recognize a person by the key.
7. **Everything that crosses a server boundary is signed.** Federation requests are signed with the server's key, profiles and device keys with the user's identity key.

## Why

- The "room owner" model is simpler and lighter than full replication as in Matrix. That matters for a server with 1 core and 1 GB of RAM. The price: a room is temporarily unavailable while its owning server is down (members keep copies of the history).
- Direct chats are the most valuable kind of conversation, so they are the exception with two copies.
