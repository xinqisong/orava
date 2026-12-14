import { ViewOffSlashIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton } from '@/components/glass'
import { GlassDialog } from '@/components/glass/GlassDialog'
import { clipImageUrl } from './clipImageUrl'

import type { useSensitiveClips } from './useSensitiveClips'

type Transfer = ReturnType<typeof useSensitiveClips>

export function SensitiveClipDialog({
  state,
  onClose,
  onConfirm,
}: {
  state: NonNullable<Transfer['dialog']>
  onClose: () => void
  onConfirm: () => void
}) {
  const { t } = useTranslation()
  const closeButton = useRef<HTMLButtonElement>(null)
  const [imageFailed, setImageFailed] = useState(false)
  const revealed = state.mode === 'revealed'
  const unmark = state.mode === 'unmark' || state.mode === 'unmarking'
  const pending = state.mode === 'loading' || state.mode === 'unmarking'
  const dismissLabel = t(revealed ? 'sensitive.hide' : 'sensitive.cancel')
  const confirmLabel = t(
    unmark ? 'sensitive.unmark' : state.picture ? 'sensitive.viewImage' : 'sensitive.view',
  )

  // Once the full view replaces confirmation, return focus to its only action.
  useLayoutEffect(() => {
    if (revealed) closeButton.current?.focus({ preventScroll: true })
  }, [revealed])

  return (
    <GlassDialog
      title={t(
        unmark
          ? 'sensitive.unmarkTitle'
          : revealed || state.direct
            ? state.picture
              ? 'sensitive.imageTitle'
              : 'sensitive.fullTitle'
            : state.picture
              ? 'sensitive.imageConfirm'
              : 'sensitive.viewTitle',
      )}
      description={t(
        pending
          ? 'sensitive.working'
          : unmark
            ? 'sensitive.unmarkHint'
            : revealed
              ? 'sensitive.revealedHint'
              : state.picture
                ? 'sensitive.imageHint'
                : 'sensitive.viewHint',
      )}
      icon={<HugeiconsIcon icon={ViewOffSlashIcon} size={18} strokeWidth={1.9} />}
      closeLabel={dismissLabel}
      closeRef={closeButton}
      onClose={onClose}
      actions={
        !revealed && !pending && !state.direct ? (
          <GlassButton
            size="sm"
            aria-label={confirmLabel}
            onClick={(event) => {
              if (event.detail <= 1) onConfirm()
            }}
          >
            {confirmLabel}
          </GlassButton>
        ) : null
      }
    >
      {revealed && state.picture && state.imageToken ? (
        imageFailed ? (
          <p role="alert" className="sensitive-dialog-error">
            {t('sensitive.imageError')}
          </p>
        ) : (
          <img
            className="sensitive-dialog-image"
            src={clipImageUrl(state.id, state.imageToken)}
            alt={t('sensitive.imageMasked')}
            draggable={false}
            referrerPolicy="no-referrer"
            onError={() => {
              setImageFailed(true)
            }}
          />
        )
      ) : revealed && !state.picture ? (
        <pre className="sensitive-dialog-content" tabIndex={0}>
          {state.text}
        </pre>
      ) : null}
      {state.error ? (
        <p role="alert" className="sensitive-dialog-error">
          {t(unmark ? 'sensitive.unmarkError' : 'sensitive.viewError')}
        </p>
      ) : null}
      {!revealed && !pending && !unmark && !state.direct ? (
        <p className="orava-dialog-note">{t('sensitive.displayOnly')}</p>
      ) : null}
    </GlassDialog>
  )
}
