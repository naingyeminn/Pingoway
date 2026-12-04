/// <reference types="vite/client" />

interface ImportMetaEnv {
  readonly VITE_API_BASE?: string;
  readonly VITE_NAMESPACE?: string;
  readonly VITE_TITLE?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}

interface Window {
  __PINGOWAY_CONFIG__?: {
    namespace?: string;
    title?: string;
  };
}
