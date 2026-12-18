import {useEffect,useRef,type ReactNode} from "react";
import {WorkspaceHeader,useMobileNavigation} from "./react/shell.tsx";
import type {BrowserSession} from "./react/api.ts";
import type {AppRecord} from "./shared/installed-apps.ts";
export {useState,useEffect,useMemo,useRef,useCallback,createElement,Fragment} from "react";
export {jsx,jsxs} from "react/jsx-runtime";
export type {JSX} from "react/jsx-runtime";
export {createRoot} from "react-dom/client";
export {Select,ActionMenu} from "./react/controls.tsx";
export {EditorPane} from "./react/pane.tsx";
export {Dialog} from "./react/dialog.tsx";
export {SettingsSheet,SettingRow,SettingSwitch,Segmented,SaveStatus} from "./react/settings-sheet.tsx";
export type {SaveState,SettingsNotice} from "./react/settings-sheet.tsx";
export {Icon} from "./react/icons.tsx";
export type {AppRecord};
export {fileWorkspaces, type FileDraft, type FileWorkspaces} from "./workspaces.ts";
export interface AppHost {
  id:string;session:BrowserSession;signal:AbortSignal;onError:(error:unknown)=>void;
  data:{get:<T>(key:string)=>Promise<AppRecord<T>|null>;put:<T>(key:string,value:T,revision:number,schemaVersion?:number)=>Promise<AppRecord<T>>;delete:(key:string,revision:number)=>Promise<void>;list:(cursor?:string)=>Promise<{items:AppRecord[];cursor:string|null}>};
  regional:()=>Promise<{timezone?:string}>;
}
export interface AppModule {mount:(element:HTMLElement,host:AppHost)=>()=>void}
/** External apps reuse Dar's shell and bounded panes, including phone focus return. */
export function AppWorkspace({host,query,onQuery,sidebar,children,details,searchLabel="Search app",onSettings}:{host:AppHost;query:string;onQuery:(value:string)=>void;sidebar:ReactNode;children:ReactNode;details?:ReactNode;searchLabel?:string;onSettings?:()=>void}){
  const nav=useMobileNavigation(),panel=useRef<HTMLElement>(null),origin=useRef<HTMLElement|null>(null),wasOpen=useRef(false);
  useEffect(()=>{if(details&&!wasOpen.current&&matchMedia("(max-width:800px)").matches)(panel.current?.querySelector<HTMLElement>("button")??panel.current)?.focus();if(!details&&wasOpen.current)origin.current?.focus();wasOpen.current=!!details;},[!!details]);
  return <div className={`app-shell extension-shell ${details?"has-extension-details":""}`}>
    <WorkspaceHeader app={`app:${host.id}`} session={host.session} onSignedOut={()=>location.assign("/")} query={query} onQuery={onQuery} searchLabel={searchLabel} onNavigation={sidebar?()=>nav.setOpen(!nav.open):undefined} navigationOpen={nav.open} navigationId={nav.id} onSettings={onSettings}/>
    <div className="extension-workspace">{nav.open&&<button className="mobile-nav-scrim" aria-label="Close navigation" onClick={()=>nav.setOpen(false)}/>}
      {sidebar&&<aside id={nav.id} ref={nav.ref} className={`sidebar ${nav.open?"is-open":""}`} onClick={event=>{if((event.target as HTMLElement).closest("button"))nav.setOpen(false);}}>{sidebar}</aside>}
      <main tabIndex={-1} onClickCapture={event=>{origin.current=(event.target as HTMLElement).closest<HTMLElement>("button")??origin.current;}}>{children}</main>
      {details&&<aside ref={panel} tabIndex={-1} className="extension-details" aria-label="Day details">{details}</aside>}
    </div>
  </div>;
}
