import tauriConf from '../src-tauri/tauri.conf.json';

// Single source for the displayed application name: the Tauri product name,
// which is also the native window title.
export const APP_NAME: string = tauriConf.productName;
