/** Which chat a `composer.top` contribution sits above (Desktop's `composer/scope.tsx`). */
import { createContext, useContext } from 'react'

export interface ComposerSessionInfo {
  sessionId: null | string
  storedSessionId: null | string
}

export const ComposerSession = createContext<ComposerSessionInfo>({ sessionId: null, storedSessionId: null })
export const useComposerSession = () => useContext(ComposerSession)
