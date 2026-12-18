import type {AppHost} from "./client.tsx";
import {request, RequestError} from "./react/api.ts";

export interface FileDraft {
  id: string;
  revision: number;
  fileId: string;
  expectedRevision: number;
  parentId: string;
  name: string;
  mediaType: string;
  size: number;
}
export interface FileWorkspaces {
  list(): Promise<FileDraft[]>;
  checkout(fileId: string, expectedRevision: number): Promise<FileDraft>;
  create(parentId: string, name: string, mediaType: string): Promise<FileDraft>;
  read(draft: FileDraft): Promise<Blob>;
  write(draft: FileDraft, content: Blob): Promise<FileDraft>;
  publish(draft: FileDraft): Promise<{fileId: string; revision: number}>;
  discard(draft: FileDraft): Promise<void>;
}

/** Private server drafts authorized by the installed app's files:workspace permission. */
export function fileWorkspaces(host: AppHost): FileWorkspaces {
  const base = `/api/v1/apps/${encodeURIComponent(host.id)}/workspaces`;
  const {signal, session: {csrfToken}} = host;
  const url = (draft: FileDraft) => `${base}/${encodeURIComponent(draft.id)}`;
  const match = (draft: FileDraft) => ({"if-match": `"${draft.revision}"`});
  const start = (input: object) => request<FileDraft>(base, {
    method: "POST", signal, body: JSON.stringify(input)
  }, csrfToken);
  return {
    list: async () => (await request<{items: FileDraft[]}>(base, {signal})).items,
    checkout: (fileId, expectedRevision) => start({fileId, expectedRevision}),
    create: (parentId, name, mediaType) => start({parentId, name, mediaType}),
    async read(draft) {
      const response = await fetch(url(draft) + "/content", {signal, headers: match(draft)});
      if (!response.ok) throw new RequestError("Cannot read this draft revision.", response.status);
      return response.blob();
    },
    write: (draft, content) => request<FileDraft>(url(draft) + "/content", {
      method: "PUT", signal, body: content, headers: {...match(draft), "content-type": "application/octet-stream"}
    }, csrfToken),
    publish: draft => request<{fileId: string; revision: number}>(url(draft) + "/publish", {
      method: "POST", signal, headers: match(draft)
    }, csrfToken),
    async discard(draft) {
      await request(url(draft), {method: "DELETE", signal, headers: match(draft)}, csrfToken);
    }
  };
}
