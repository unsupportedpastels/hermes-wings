/** Native asks for the chain only while one exists; the chain itself is Desktop's own code. */
import { type ComposerDraft, runComposerMiddleware } from '@/app/chat/composer/contrib'

import { on, post } from './native'

const strings = (draft: ComposerDraft) => ({
  text: draft.text,
  userText: typeof draft.userText === 'string' ? draft.userText : undefined,
  // Ids only: native keeps the files and drops the ones a handler removed.
  attachments: Array.isArray(draft.attachments) ? draft.attachments.map(a => String((a as any)?.id)) : undefined
})

on('middleware', async ({ seq, draft }) => {
  // Desktop's chain never rejects, and sends nothing for a result that is not a draft.
  const next = await runComposerMiddleware(draft)
  if (typeof next?.text === 'string') {
    post('middleware', { seq, draft: strings(next) })
  } else {
    post('middleware', { seq, cancelled: true })
  }
})
