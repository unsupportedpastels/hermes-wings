/** Desktop's plugin request table, noticing plugins that answer their own Python half. */
import * as real from 'reference:contrib/plugin-requests'

import { begin } from '../pending'

export * from 'reference:contrib/plugin-requests'

export const registerPluginRequestHandler: typeof real.registerPluginRequestHandler = (...args) => {
  const off = real.registerPluginRequestHandler(...args)
  const end = begin('a request handler')
  return () => {
    end()
    off()
  }
}
