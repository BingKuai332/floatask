(() => {
'use strict';
const calls = new Map(), listeners = new Map(), buffered = new Map();
const { theme } = window.__floataskBootstrap;
let { language } = window.__floataskBootstrap;
let serial = 0;
const post = (channel, arg, id) => window.ipc.postMessage(JSON.stringify({channel,arg,id}));
const ipcRenderer = {
 send: (channel, arg) => post(channel, arg),
 invoke: (channel,arg) => new Promise((resolve,reject) => {
  const id = ++serial;
  calls.set(id,{resolve,reject});
  try { post(channel,arg,id); } catch (error) { calls.delete(id); reject(error); }
 }),
 on(channel,cb) {
  if (!listeners.has(channel)) listeners.set(channel,new Set());
  listeners.get(channel).add(cb);
  if (buffered.has(channel)) { const value = buffered.get(channel); buffered.delete(channel); queueMicrotask(()=>cb(null,value)); }
 },
 removeListener(channel,cb) {listeners.get(channel)?.delete(cb);}
};
const subscribe = (channel, callback) => {
 const listener = (_, value) => callback(value);
 ipcRenderer.on(channel,listener);
 return () => ipcRenderer.removeListener(channel,listener);
};
window.chrome.webview.addEventListener('message', ({data: message}) => {
 if (message.id !== undefined) {
  const call = calls.get(message.id); if (!call) return;
  calls.delete(message.id);
  if (message.error) call.reject(new Error(message.error)); else call.resolve(message.value);
 } else {
  if (message.channel === 'language:update') language = message.value.language;
  const handlers=listeners.get(message.channel);
  if (handlers?.size) for(const cb of handlers) cb(null,message.value);
  else buffered.set(message.channel,message.value);
 }
});
document.addEventListener('DOMContentLoaded', () => post('host:ready'));
document.addEventListener('mousedown', e=>{
 if(e.button===0 && e.target.closest('.drag') && !e.target.closest('.no-drag,button,input,textarea,select,a,[role=button]')) post('host:drag');
});
Object.defineProperty(window, 'floatask', { value: Object.freeze({
  initialTheme: theme,
  startSelection: () => ipcRenderer.send('app:start-selection'),
  getAppInfo: () => ipcRenderer.invoke('app:info'),

  // Result window
  onResultInit: (cb) => subscribe('result:init', cb),
  onResultEvent: (cb) => subscribe('result:event', cb),
  onOcrGuard: (cb) => subscribe('result:ocr-guard', cb),
  resolveOcrGuard: (ok) => ipcRenderer.send('result:ocr-guard-response', Boolean(ok)),
  getResultState: () => ipcRenderer.invoke('session:state'),
  ask: (question) => ipcRenderer.send('session:ask', question),
  stop: () => ipcRenderer.send('session:stop'),
  retry: () => ipcRenderer.send('session:retry'),
  regenerate: () => ipcRenderer.send('session:regenerate'),
  addShot: () => ipcRenderer.send('session:add-shot'),
  setManualText: (text) => ipcRenderer.send('session:manual', text),
  correctOcr: (text) => ipcRenderer.send('session:correct-ocr', text),
  setWebEnabled: (enabled) => ipcRenderer.send('session:web', Boolean(enabled)),
  closeResult: () => ipcRenderer.send('result:close'),
  collapseResult: (collapsed) => ipcRenderer.send('result:collapse', Boolean(collapsed)),
  onResultCollapsed: (cb) => subscribe('result:collapsed', cb),
  setPinned: (pinned) => ipcRenderer.send('result:pin', Boolean(pinned)),
  toggleResultExpand: () => ipcRenderer.send('result:toggle-expand'),
  onResultMode: (cb) => subscribe('result:mode', cb),

  setHotkeyRecording: (enabled) => ipcRenderer.invoke('hotkey:recording', Boolean(enabled)),
  testModelProfile: (task, patch) => ipcRenderer.invoke('settings:test-profile', { task, patch }),
  getUpdateState: () => ipcRenderer.invoke('updates:state'),
  checkUpdates: () => ipcRenderer.invoke('updates:check'),
  downloadUpdate: () => ipcRenderer.invoke('updates:download'),
  installUpdate: () => ipcRenderer.invoke('updates:install'),
  onUpdateState: (cb) => subscribe('updates:state', cb),

  // Screenshot translation
  onTranslateInit: (cb) => subscribe('translate:init', cb),
  onTranslateEvent: (cb) => subscribe('translate:event', cb),
  collapseTranslate: (collapsed) => ipcRenderer.send('translate:collapse', Boolean(collapsed)),
  onTranslateCollapsed: (cb) => subscribe('translate:collapsed', cb),
  retranslate: (target) => ipcRenderer.send('translate:retry', target),
  searchTranslation: (text) => ipcRenderer.send('translate:search', text),
  closeTranslate: () => ipcRenderer.send('translate:close'),

  // Settings
  getSettings: () => ipcRenderer.invoke('settings:get'),
  saveSettings: (patch) => ipcRenderer.invoke('settings:save', patch),
  previewTheme: (preference) => ipcRenderer.send('settings:preview-theme', preference),
  testConnection: (draft) => ipcRenderer.invoke('settings:test', draft),
  closeSettings: () => ipcRenderer.send('settings:close'),
  openSettings: () => ipcRenderer.send('app:settings'),

  // Font / reading appearance
  openFontWindow: () => ipcRenderer.send('font:open'),
  closeFontWindow: () => ipcRenderer.send('font:close'),
  listFonts: () => ipcRenderer.invoke('fonts:list'),
  getFont: () => ipcRenderer.invoke('font:get'),
  importFont: () => ipcRenderer.invoke('font:import'),
  applyFont: (font) => ipcRenderer.invoke('font:apply', font),
  onFontUpdated: (cb) => subscribe('font:update', cb),

  // History
  openHistory: () => ipcRenderer.send('history:open'),
  closeHistory: () => ipcRenderer.send('history:close'),
  listHistory: (options) => ipcRenderer.invoke('history:list', options),
  getHistoryRecord: (id) => ipcRenderer.invoke('history:get', id),
  setHistoryFavorite: (id, favorite) => ipcRenderer.invoke('history:favorite', { id, favorite }),
  deleteHistoryRecord: (id) => ipcRenderer.invoke('history:delete', id),
  clearHistory: (keepFavorites) => ipcRenderer.invoke('history:clear', keepFavorites),
  onHistoryShowRecord: (cb) => subscribe('history:show-record', cb),

  resumeHistory: (id) => ipcRenderer.invoke('history:resume', id),
  onHistoryUpdated: (cb) => subscribe('history:update', cb),

  // Language
  setLanguage: (language) => ipcRenderer.invoke('app:set-language', language),
  getLanguage: () => Promise.resolve(language),
  onLanguageUpdated: (cb) => subscribe('language:update', cb),

  // Theme
  onThemeUpdated: (cb) => subscribe('theme:update', cb),

  // Small utilities
  openExternal: (url) => ipcRenderer.invoke('app:open-external', url),
  getDiagnostics: () => ipcRenderer.invoke('app:diagnostics'),
  copyText: (text) => ipcRenderer.invoke('app:copy', text),
  readClipboard: () => ipcRenderer.invoke('app:read-clipboard'),
  quitApp: () => ipcRenderer.send('app:quit')
}) });
})();
