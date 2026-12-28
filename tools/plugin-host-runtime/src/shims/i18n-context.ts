/** English only: the native app has one language, so there is no config-backed locale to follow. */
import { getRuntimeI18nLocale, runtimeTranslations } from '@/i18n/runtime'

export const useI18n = () => ({
  isSavingLocale: false,
  locale: getRuntimeI18nLocale(),
  saveError: null,
  setLocale: async () => undefined,
  t: runtimeTranslations()
})
