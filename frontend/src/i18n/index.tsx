import { useEffect, type ReactNode } from 'react';
import { zhCN, type Dict } from './zh-CN';
import { I18nContext, type I18nContextValue } from './context';

const t = (key: keyof Dict) => zhCN[key] ?? String(key);

const value: I18nContextValue = { t };

export function I18nProvider({ children }: { children: ReactNode }) {
  useEffect(() => {
    document.documentElement.lang = 'zh-CN';
  }, []);

  return (
    <I18nContext.Provider value={value}>
      {children}
    </I18nContext.Provider>
  );
}
