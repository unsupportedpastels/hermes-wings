/** nanostores, noticing plugins that listen to a store: a changed setting may make them register something. */
import * as real from 'nanostores'

import { tracked } from '../pending'

export * from 'nanostores'

const watch = <S>(store: S): S => {
  const it = store as any
  it.listen = tracked('a store listener', it.listen)
  return store
}
export const atom: typeof real.atom = ((...args: any[]) => watch((real.atom as any)(...args))) as any
export const computed: typeof real.computed = ((...args: any[]) => watch((real.computed as any)(...args))) as any
