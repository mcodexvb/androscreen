// AndroScreen relay.
//
// Passes bytes between a PC and one of its paired tablets when they can't
// reach each other directly. The bytes are the usual TLS session between
// the two (pinned certificate, device key), so the relay can't read or
// change them; it only sees a room name.
//
// - A room is named after a hash of the pairing (only the PC and that
//   tablet can compute it), so strangers can't find or join it.
// - The PC keeps one idle connection open per paired tablet
//   (/r/<room>?role=pc). Idle connections cost nothing: the room sleeps.
// - When the tablet connects (/r/<room>?role=tablet), it is paired with an
//   idle PC connection, the PC is told "start", and from then on binary
//   messages are passed through in both directions.

import { DurableObject } from "cloudflare:workers";

const ROOM = /^[0-9a-f]{64}$/;
/// Connections one room may hold (idle PC sockets plus sessions).
const MAX_SOCKETS = 8;

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const m = url.pathname.match(/^\/r\/([^/]+)$/);
    if (!m || !ROOM.test(m[1])) {
      return new Response("AndroScreen relay\n", { status: 404 });
    }
    if (request.headers.get("Upgrade") !== "websocket") {
      return new Response("Expected a WebSocket", { status: 426 });
    }
    const role = url.searchParams.get("role");
    if (role !== "pc" && role !== "tablet") {
      return new Response("Unknown role", { status: 400 });
    }
    return env.ROOMS.getByName(m[1]).fetch(request);
  },
};

export class Room extends DurableObject {
  async fetch(request) {
    const role = new URL(request.url).searchParams.get("role");
    const sockets = this.ctx.getWebSockets();
    if (sockets.length >= MAX_SOCKETS) {
      return new Response("Room full", { status: 429 });
    }
    let partner = null;
    if (role === "tablet") {
      partner = sockets.find((ws) => {
        const a = ws.deserializeAttachment();
        return a && a.role === "pc" && !a.sid;
      });
      if (!partner) {
        // Answer with a WebSocket that closes at once with a reason, so
        // the app can tell the person the PC isn't connected to the relay.
        const [client, server] = Object.values(new WebSocketPair());
        server.accept();
        server.close(4404, "The PC is not connected to the relay");
        return new Response(null, { status: 101, webSocket: client });
      }
    }
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server);
    if (partner) {
      const sid = crypto.randomUUID();
      server.serializeAttachment({ role, sid });
      partner.serializeAttachment({ role: "pc", sid });
      partner.send("start");
    } else {
      server.serializeAttachment({ role, sid: null });
    }
    return new Response(null, { status: 101, webSocket: client });
  }

  partnerOf(ws) {
    const a = ws.deserializeAttachment();
    if (!a || !a.sid) return null;
    return (
      this.ctx.getWebSockets().find((o) => {
        if (o === ws) return false;
        const b = o.deserializeAttachment();
        return b && b.sid === a.sid;
      }) || null
    );
  }

  async webSocketMessage(ws, message) {
    // Only binary data is passed on; text is reserved for the relay.
    if (typeof message === "string") return;
    const p = this.partnerOf(ws);
    if (p) {
      try {
        p.send(message);
      } catch {
        ws.close(1011, "partner gone");
      }
    }
  }

  async webSocketClose(ws, code, reason) {
    const p = this.partnerOf(ws);
    if (p) {
      try {
        p.close(1000, "the other side left");
      } catch {}
    }
    try {
      ws.close();
    } catch {}
  }

  async webSocketError(ws) {
    await this.webSocketClose(ws, 1011, "error");
  }
}
