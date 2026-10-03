import * as Y from "yjs";
import * as sync from "y-protocols/sync";
import * as awareness from "y-protocols/awareness";
import * as encoding from "lib0/encoding";
import * as decoding from "lib0/decoding";

export type DocumentStatus = "connecting" | "synced" | "saving" | "offline" | "denied";
export class DocumentProvider {
  readonly doc = new Y.Doc();
  readonly awareness = new awareness.Awareness(this.doc);
  private socket?: WebSocket;
  private retry?: ReturnType<typeof setTimeout>;
  private stopped = false;
  private attempt = 0;
  private token?: string;
  private listeners = new Set<(status: DocumentStatus) => void>();
  status: DocumentStatus = "connecting";
  ready = false;
  user = {name:"Participant",color:"#6d65d8"};

  constructor(readonly id: string, csrfToken?: string, readonly readOnly = false) {
    this.token = csrfToken;
    this.doc.on("update", this.onUpdate);
    this.awareness.on("update", this.onAwareness);
  }
  subscribe(callback: (status: DocumentStatus) => void) {
    this.listeners.add(callback); callback(this.status);
    return () => { this.listeners.delete(callback); };
  }
  private setStatus(status: DocumentStatus) {
    this.status = status; this.listeners.forEach((callback) => callback(status));
  }
  private send(bytes: Uint8Array) {
    if (this.socket?.readyState === WebSocket.OPEN) this.socket.send(new Uint8Array(bytes).buffer);
  }
  private onUpdate = (update: Uint8Array, origin: unknown) => {
    if (origin === this || this.readOnly) return;
    this.setStatus(this.socket?.readyState === WebSocket.OPEN ? "saving" : "offline");
    const encoder = encoding.createEncoder(); encoding.writeVarUint(encoder, 0);
    sync.writeUpdate(encoder, update); this.send(encoding.toUint8Array(encoder));
  };
  private onAwareness = ({added, updated, removed}: {added:number[];updated:number[];removed:number[]}, origin:unknown) => {
    if (origin === this) return;
    const clients=[...added,...updated,...removed].filter((id)=>id===this.doc.clientID);
    if(!clients.length)return;
    const encoder = encoding.createEncoder(); encoding.writeVarUint(encoder, 1);
    encoding.writeVarUint8Array(encoder, awareness.encodeAwarenessUpdate(this.awareness, clients));
    this.send(encoding.toUint8Array(encoder));
  };
  async connect() {
    if (this.stopped) return;
    this.setStatus("connecting");
    try {
      if (!this.token || this.user.name === "Participant") {
        const session = await fetch("/auth/session", {credentials:"same-origin"});
        if (!session.ok) throw new Error("denied");
        const data = await session.json(); this.token = data.csrfToken;
        this.user={name:data.user.name,color:"#6d65d8"};
        this.awareness.setLocalStateField("user",this.user);
      }
      const response = await fetch(`/api/v1/documents/${encodeURIComponent(this.id)}/connection`, {
        method:"POST", credentials:"same-origin", headers:{"X-Foundry-CSRF":this.token!},
      });
      if ([401,403,404].includes(response.status)) throw new Error("denied");
      if (!response.ok) throw new Error("offline");
      const grant = await response.json();
      if (this.stopped) return;
      const url = new URL(grant.url, window.location.origin);
      url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
      const socket = new WebSocket(url); this.socket = socket; socket.binaryType="arraybuffer";
      socket.onopen = () => {
        this.attempt = 0;
        const encoder = encoding.createEncoder(); encoding.writeVarUint(encoder,0);
        sync.writeSyncStep1(encoder,this.doc);this.send(encoding.toUint8Array(encoder));
        this.onAwareness({added:[this.doc.clientID],updated:[],removed:[]},null);
      };
      socket.onmessage = (event) => {
        try { this.receive(new Uint8Array(event.data as ArrayBuffer)); }
        catch { socket.close(); }
      };
      socket.onclose = () => {
        if (this.stopped || this.status === "denied") return;
        this.setStatus("offline"); this.reconnect();
      };
      socket.onerror = () => socket.close();
    } catch (error) {
      if (this.stopped) return;
      const denied = error instanceof Error && error.message === "denied";
      this.setStatus(denied ? "denied" : "offline");
      if (!denied) this.reconnect();
    }
  }
  private receive(bytes: Uint8Array) {
    const decoder = decoding.createDecoder(bytes); const tag = decoding.readVarUint(decoder);
    if (tag === 0) {
      const encoder = encoding.createEncoder(); encoding.writeVarUint(encoder,0);
      // Read-only viewers synchronize from the server but never send their state as an edit.
      const subtype = bytes[1];
      if (this.readOnly && subtype === 0) return;
      sync.readSyncMessage(decoder,encoder,this.doc,this);
      if (encoding.length(encoder)>1) this.send(encoding.toUint8Array(encoder));
      if (subtype === 1) { this.ready=true; this.setStatus(this.readOnly ? "synced" : this.status); }
    } else if (tag === 1) {
      awareness.applyAwarenessUpdate(this.awareness,decoding.readVarUint8Array(decoder),this);
    } else if (tag === 2) {
      this.setStatus("denied"); this.socket?.close();
    } else if (tag === 127) {
      const persisted=Y.decodeStateVector(decoding.readVarUint8Array(decoder));
      const current=Y.decodeStateVector(Y.encodeStateVector(this.doc));
      const saved=[...current].every(([client,clock])=>(persisted.get(client)||0)>=clock);
      if(saved) this.setStatus("synced");
    }
  }
  private reconnect() {
    if(this.retry || this.stopped) return;
    const delay=Math.min(1000*2**this.attempt++,15000);
    this.retry=setTimeout(()=>{this.retry=undefined;void this.connect();},delay);
  }
  destroy() {
    this.awareness.setLocalState(null); this.stopped=true;
    if(this.retry)clearTimeout(this.retry);
    this.socket?.close();this.doc.off("update",this.onUpdate);this.awareness.off("update",this.onAwareness);
    this.awareness.destroy();this.doc.destroy();this.listeners.clear();
  }
}
