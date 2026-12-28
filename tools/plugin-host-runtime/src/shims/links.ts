export const openExternalLink = (url: string): void =>
  void (window as any).hermesDesktop.openExternal(url).catch(() => undefined)
