import { LockKeyIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useLayoutEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassSelect } from '@/components/glass'
import { cn } from '@/lib/cn'

import { displayPrivateName, type usePrivateTransfer } from './usePrivateTransfer'

type Transfer = ReturnType<typeof usePrivateTransfer>

export function PrivatePanelToggle({
  transfer,
  compact,
}: {
  transfer: Transfer
  compact: boolean
}) {
  const { t } = useTranslation()
  const count = transfer.items?.length ?? 0
  const label = count > 0 ? t('panel.private.inboxCount', { count }) : t('panel.private.entry')
  return (
    <GlassButton
      size={compact ? 'icon' : 'sm'}
      className="panel-private-toggle"
      aria-label={label}
      title={label}
      aria-expanded={transfer.open}
      onClick={transfer.open ? transfer.back : transfer.show}
      disabled={transfer.open && (transfer.session !== null || transfer.action !== null)}
    >
      <HugeiconsIcon icon={LockKeyIcon} size={16} strokeWidth={1.9} />
      {!compact ? <span>{t('panel.private.entry')}</span> : null}
      {count > 0 ? <span className="panel-private-dot" aria-hidden="true" /> : null}
    </GlassButton>
  )
}

export function PrivateInbox({ transfer }: { transfer: Transfer }) {
  const { t } = useTranslation()
  const item = transfer.items?.[0]
  if (
    !item ||
    transfer.session ||
    (transfer.open &&
      transfer.action &&
      transfer.action !== 'copy' &&
      transfer.action !== 'discard')
  )
    return null
  const busy = transfer.action !== null
  return (
    <aside
      aria-label={t('panel.private.inboxLabel')}
      className="panel-private-inbox"
      data-glass-skip=""
    >
      <div className="panel-private-inbox-label">
        <span>{t('settings.private.received')}</span>
        {(transfer.items?.length ?? 0) > 1 ? (
          <span className="panel-private-note">
            {t('panel.private.inboxCount', { count: transfer.items?.length })}
          </span>
        ) : null}
      </div>
      <div className="panel-private-actions">
        <GlassButton
          size="sm"
          disabled={busy}
          title={t('settings.private.copyLimit')}
          onClick={(e) => {
            if (e.detail <= 1) transfer.inboxAction('copy', item.inboxId)
          }}
        >
          {t('settings.private.copy')}
        </GlassButton>
        <GlassButton
          size="sm"
          variant="ghost"
          disabled={busy}
          onClick={(e) => {
            if (e.detail <= 1) transfer.inboxAction('discard', item.inboxId)
          }}
        >
          {t('settings.private.discard')}
        </GlassButton>
      </div>
    </aside>
  )
}

export function PrivatePanelNotice({ transfer }: { transfer: Transfer }) {
  const { t } = useTranslation()
  if (!transfer.notice) return null
  const { error, key } = transfer.notice
  const isPanelKey = key === 'noFreshText'
  return (
    <p
      role={error ? 'alert' : 'status'}
      className={cn('panel-private-note', error && 'panel-private-error')}
    >
      {t((isPanelKey ? 'panel.private.' : 'settings.private.') + key)}
    </p>
  )
}

export function PrivatePanel({ transfer }: { transfer: Transfer }) {
  const { t, i18n } = useTranslation()
  const section = useRef<HTMLElement>(null)
  const { action, session, revoked, isReady, statusError } = transfer

  // 每次呼出可能重建视图，但只把焦点放标题区域，不让 Enter 意外发送。
  useLayoutEffect(() => {
    section.current?.focus({ preventScroll: true })
  }, [])

  const deviceLabel = (name: string, id: string) =>
    `${name || t('panel.private.unnamed')} · ${id.slice(0, 8)}`
  const target = session ? deviceLabel(session.name, session.peerId) : null
  const sending = action === 'sending'
  const starting = action === 'arming'
  const capturing = session !== null || starting
  const busy = action !== null
  const sendLabel = target
    ? t('panel.private.sendTo', { device: '\u2068' + target + '\u2069' })
    : ''
  return (
    <section
      ref={section}
      tabIndex={-1}
      aria-labelledby="panel-private-heading"
      className="panel-private-body"
      data-glass-skip=""
    >
      <h2 id="panel-private-heading">{t('settings.private.title')}</h2>
      {sending ? (
        <p role="status">{t('settings.private.sending')}</p>
      ) : session ? (
        <>
          <p role={revoked ? 'alert' : 'status'}>
            {t(revoked ? 'panel.private.revoked' : 'panel.private.armedHint')}
          </p>
          <p className="panel-private-note">
            {t('panel.private.until', {
              time: new Intl.DateTimeFormat(i18n.language, { timeStyle: 'medium' }).format(
                session.expires,
              ),
            })}
          </p>
          <div className="panel-private-actions">
            {!revoked ? (
              <GlassButton
                size="sm"
                className="panel-private-send"
                disabled={busy}
                title={sendLabel}
                onClick={(e) => {
                  if (e.detail <= 1) transfer.send()
                }}
              >
                <span>{action === 'preparing' ? t('app.loading') : sendLabel}</span>
              </GlassButton>
            ) : null}
            <GlassButton
              size="sm"
              variant="ghost"
              disabled={action === 'cancelling'}
              onClick={transfer.cancel}
            >
              {t('settings.private.cancel')}
            </GlassButton>
          </div>
        </>
      ) : capturing ? (
        <div className="panel-private-actions">
          <p role="status">{t('app.loading')}</p>
          <GlassButton size="sm" variant="ghost" onClick={transfer.cancel}>
            {t('settings.private.cancel')}
          </GlassButton>
        </div>
      ) : (
        <>
          <p className="panel-private-note">{t('panel.private.startHint')}</p>
          <div className="panel-private-actions">
            {transfer.targets.length > 0 ? (
              <>
                {transfer.targets.length === 1 && transfer.peer ? (
                  <p className="panel-private-device">
                    <bdi>
                      {deviceLabel(displayPrivateName(transfer.peer.name), transfer.peer.deviceId)}
                    </bdi>
                  </p>
                ) : (
                  <GlassSelect
                    className="panel-private-select"
                    disabled={busy}
                    label={t('settings.private.pick')}
                    items={transfer.targets.map((d) => ({
                      value: d.deviceId,
                      label: deviceLabel(displayPrivateName(d.name), d.deviceId),
                    }))}
                    value={transfer.peer?.deviceId ?? null}
                    onChange={transfer.choose}
                  />
                )}
                <GlassButton
                  size="sm"
                  disabled={busy || !isReady || !transfer.peer}
                  onClick={transfer.begin}
                >
                  {t('settings.private.begin')}
                </GlassButton>
              </>
            ) : null}
            {!isReady ? (
              <span className="panel-private-note">
                {t(statusError ? 'settings.private.unavailable' : 'settings.private.needSync')}
              </span>
            ) : transfer.targets.length === 0 ? (
              <span className="panel-private-note">{t('settings.private.noTargets')}</span>
            ) : null}
            <GlassButton size="sm" variant="ghost" disabled={busy} onClick={transfer.back}>
              {t('panel.private.back')}
            </GlassButton>
          </div>
        </>
      )}
      {!sending ? <p className="panel-private-note">{t('panel.private.warning')}</p> : null}
      <PrivatePanelNotice transfer={transfer} />
      <PrivateInbox transfer={transfer} />
      {transfer.inboxUnavailable && !capturing && !sending ? (
        <div className="panel-private-actions">
          <span className="panel-private-note">{t('settings.private.inboxError')}</span>
          <GlassButton
            size="sm"
            variant="ghost"
            disabled={busy}
            onClick={() => {
              void transfer.refreshInbox()
            }}
          >
            {t('app.retry')}
          </GlassButton>
        </div>
      ) : null}
    </section>
  )
}
