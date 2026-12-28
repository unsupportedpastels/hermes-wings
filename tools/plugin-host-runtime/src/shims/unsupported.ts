/** One visible notice per plugin door that Wings does not implement. */
import { post } from '../native'

const told = new Set<string>()

export function unsupported(what: string): Error {
  if (!told.has(what)) {
    told.add(what)
    console.warn(`[plugins] ${what} is not supported in Hermes Wings`)
    post('unsupported', { what })
  }
  return new Error(`${what} is not supported in Hermes Wings`)
}
