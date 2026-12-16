import { Activity01Icon, LinkSquare02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton } from '@/components/glass'
import { GlassDialog } from '@/components/glass/GlassDialog'
import { NativeButton } from '@/components/glass/Native'
import { Skeleton } from '@/components/ui/Skeleton'
import { commands, type DiagnosticEntry } from '@/lib/ipc'

import './about-support.css'

type Diagnostics = 'loading' | 'error' | DiagnosticEntry[]

export function AboutSupport() {
  const { t } = useTranslation()
  const closeRef = useRef<HTMLButtonElement>(null)
  const request = useRef(0)
  const [logs, setLogs] = useState<Diagnostics | null>(null)
  const [issue, setIssue] = useState<'idle' | 'busy' | 'error'>('idle')

  async function readLogs() {
    const id = ++request.current
    setLogs('loading')
    try {
      const result = await commands.supportDiagnostics()
      if (request.current === id) setLogs(result)
    } catch {
      if (request.current === id) setLogs('error')
    }
  }

  async function openIssue() {
    setIssue('busy')
    try {
      await commands.supportOpenIssue()
      setIssue('idle')
    } catch {
      setIssue('error')
    }
  }

  return (
    <>
      <div className="settings-actions about-support">
        <GlassButton
          size="sm"
          variant="secondary"
          aria-haspopup="dialog"
          onClick={() => void readLogs()}
        >
          <HugeiconsIcon icon={Activity01Icon} aria-hidden="true" />
          {t('settings.about.diagnostics')}
        </GlassButton>
        <GlassButton
          size="sm"
          variant="secondary"
          disabled={issue === 'busy'}
          onClick={() => void openIssue()}
        >
          {t('settings.about.issue')}
          <HugeiconsIcon icon={LinkSquare02Icon} aria-hidden="true" />
        </GlassButton>
      </div>
      <p className="settings-note">{t('settings.about.notice')}</p>
      {issue === 'error' ? (
        <p role="alert" className="settings-error about-issue-error">
          {t('settings.about.browserError')}{' '}
          <span>https://github.com/xinqisong/orava/issues/new</span>
        </p>
      ) : null}
      {logs !== null ? (
        <GlassDialog
          title={t('settings.about.diagnostics')}
          description={t('settings.about.scope')}
          icon={<HugeiconsIcon icon={Activity01Icon} size={18} />}
          closeRef={closeRef}
          closeLabel={t('app.close')}
          onClose={() => {
            ++request.current
            setLogs(null)
          }}
          actions={
            <NativeButton size="sm" disabled={logs === 'loading'} onClick={() => void readLogs()}>
              {logs === 'error' ? t('app.retry') : t('settings.about.refresh')}
            </NativeButton>
          }
        >
          <DiagnosticRows logs={logs} />
        </GlassDialog>
      ) : null}
    </>
  )
}

function DiagnosticRows({ logs }: { logs: Diagnostics }) {
  const { t, i18n } = useTranslation()
  if (logs === 'loading') {
    return (
      <div role="status">
        <span className="sr-only">{t('app.loading')}</span>
        <Skeleton className="h-4 w-4/5" />
        <Skeleton className="mt-2 h-4 w-3/5" />
      </div>
    )
  }
  if (logs === 'error') {
    return (
      <p role="alert" className="settings-error">
        {t('settings.about.readError')}
      </p>
    )
  }
  if (!logs.length) {
    return (
      <p role="status" className="settings-note">
        {t('settings.about.empty')}
      </p>
    )
  }
  const localTime = new Intl.DateTimeFormat(i18n.language, {
    dateStyle: 'medium',
    timeStyle: 'medium',
  })
  return (
    <ol className="about-log" tabIndex={0} aria-label={t('settings.about.diagnostics')}>
      {logs.map(({ at, level, event, peerTrace, phase, durationMs, coalesced }, i) => (
        <li key={i}>
          <div>
            <time dateTime={at}>{localTime.format(new Date(at))}</time>
            <span data-level={level}>{t('settings.about.level.' + level)}</span>
          </div>
          {t('settings.about.event.' + event)}
          {peerTrace ? (
            <span className="settings-note">
              {t('settings.about.diagnosticPeer', { id: peerTrace })}
            </span>
          ) : null}
          {phase ? (
            <span className="settings-note">{t('settings.about.phase.' + phase)}</span>
          ) : null}
          {durationMs != null ? (
            <span className="settings-note">
              {t('settings.about.diagnosticDuration', { ms: durationMs })}
            </span>
          ) : null}
          {coalesced != null ? (
            <span className="settings-note">
              {t('settings.about.diagnosticCoalesced', { count: coalesced })}
            </span>
          ) : null}
        </li>
      ))}
    </ol>
  )
}
