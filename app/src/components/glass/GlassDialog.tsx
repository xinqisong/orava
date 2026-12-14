import { Dialog } from '@base-ui/react/dialog'
import { type ReactNode, type RefObject } from 'react'

import { GlassButton, GlassCard } from '@/components/glass'

import './glass-dialog.css'

interface GlassDialogProps {
  title: string
  description: string
  icon: ReactNode
  closeLabel: string
  closeRef: RefObject<HTMLButtonElement | null>
  closeDisabled?: boolean
  onClose: () => void
  actions?: ReactNode
  children?: ReactNode
}

/** Modal layer shared by panel flows. All content is excluded from the glass sampler. */
export function GlassDialog({
  title,
  description,
  icon,
  closeLabel,
  closeRef,
  closeDisabled = false,
  onClose,
  actions,
  children,
}: GlassDialogProps) {
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open && !closeDisabled) onClose()
      }}
    >
      <Dialog.Portal>
        <Dialog.Backdrop className="orava-dialog-backdrop" data-glass-skip="" />
        <Dialog.Viewport className="orava-dialog-viewport">
          <Dialog.Popup
            className="orava-dialog-popup"
            initialFocus={closeRef}
            finalFocus={() => document.hasFocus()}
            aria-modal="true"
            data-orava-dialog=""
            onKeyDown={(event) => {
              // Only an intentionally focused button may act on Enter. Do not let a held key
              // reactivate the history or skip the confirm step as the panel changes.
              if (
                event.key !== 'Enter' ||
                event.altKey ||
                event.ctrlKey ||
                event.metaKey ||
                event.shiftKey
              )
                return
              const button = event.target
              if (
                !(button instanceof HTMLButtonElement) ||
                button.disabled ||
                event.defaultPrevented
              )
                return
              event.preventDefault()
              if (!event.repeat) button.click()
            }}
            data-glass-skip=""
          >
            <GlassCard surface="group" className="orava-dialog-surface">
              <div className="orava-dialog-inner">
                <header className="orava-dialog-heading">
                  <span aria-hidden="true" className="orava-dialog-icon">
                    {icon}
                  </span>
                  <div>
                    <Dialog.Title className="orava-dialog-title">{title}</Dialog.Title>
                    <Dialog.Description className="orava-dialog-description">
                      {description}
                    </Dialog.Description>
                  </div>
                </header>
                {children}
                <footer className="orava-dialog-actions">
                  <Dialog.Close
                    render={
                      <GlassButton
                        size="sm"
                        ref={closeRef}
                        disabled={closeDisabled}
                        variant={actions ? 'ghost' : 'default'}
                        aria-label={closeLabel}
                      />
                    }
                  >
                    {closeLabel}
                  </Dialog.Close>
                  {actions}
                </footer>
              </div>
            </GlassCard>
          </Dialog.Popup>
        </Dialog.Viewport>
      </Dialog.Portal>
    </Dialog.Root>
  )
}
