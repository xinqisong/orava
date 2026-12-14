import { Download01Icon, Shield01Icon, Upload01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { type SubmitEvent, useEffect, useLayoutEffect, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard } from '@/components/glass'
import { GlassDialog } from '@/components/glass/GlassDialog'
// Keep critical text legible in the modal portal; use the shared glass DOM controls.
import { NativeButton, NativeTabs } from '@/components/glass/Native'
import { commands, type BackupPreviewDto_Serialize } from '@/lib/ipc'

import './backup-settings.css'

type Scope = 'all' | 'pinned'
type Flow =
  | { kind: 'export' }
  | { kind: 'choosing' }
  | { kind: 'password'; token: string }
  | { kind: 'preview'; preview: BackupPreviewDto_Serialize }
  | { kind: 'retry' }

const BACKUP_ERRORS = new Map([
  ['backup_wrong_password_or_damaged', 'passwordOrDamaged'],
  ['backup_invalid_password', 'invalidPassword'],
  ['backup_unsupported', 'unsupported'],
  ['backup_too_large', 'tooLarge'],
  ['backup_io_failed', 'io'],
  ['backup_busy', 'busy'],
  ['backup_preview_expired', 'expired'],
  ['backup_destination_exists', 'destinationExists'],
  ['backup_invalid_format', 'invalidFormat'],
])

function errorKey(error: unknown) {
  const code =
    typeof error === 'object' &&
    error !== null &&
    'message' in error &&
    typeof error.message === 'string'
      ? error.message
      : ''
  return BACKUP_ERRORS.get(code) ?? 'generic'
}

function cancelToken(token: string | null) {
  if (token) void commands.backupCancel(token).catch(() => {})
}

export function BackupSettings({
  disabled,
  onImported,
}: {
  disabled: boolean
  onImported: () => void
}) {
  const { t, i18n } = useTranslation()
  const baseId = useId()
  const passwordRef = useRef<HTMLInputElement>(null)
  const confirmationRef = useRef<HTMLInputElement>(null)
  const closeRef = useRef<HTMLButtonElement>(null)
  const exportRef = useRef<HTMLButtonElement>(null)
  const restoreRef = useRef<HTMLButtonElement>(null)
  const openedBy = useRef<'export' | 'restore'>('export')
  const restoreFocus = useRef(false)
  const mounted = useRef(false)
  const lock = useRef(false)
  const tokenRef = useRef<string | null>(null)
  const [flow, setFlow] = useState<Flow | null>(null)
  const [busy, setBusy] = useState(false)
  const [scope, setScope] = useState<Scope>('all')
  const [problem, setProblem] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  useEffect(() => {
    mounted.current = true
    const clearOnBlur = () => {
      if (passwordRef.current) passwordRef.current.value = ''
      if (confirmationRef.current) confirmationRef.current.value = ''
    }
    window.addEventListener('blur', clearOnBlur)
    return () => {
      mounted.current = false
      window.removeEventListener('blur', clearOnBlur)
      cancelToken(tokenRef.current)
      tokenRef.current = null
    }
  }, [])

  useEffect(() => {
    if (flow || !restoreFocus.current) return
    restoreFocus.current = false
    if (document.hasFocus()) {
      const trigger = openedBy.current === 'export' ? exportRef : restoreRef
      trigger.current?.focus({ preventScroll: true })
    }
  }, [flow])

  useEffect(() => {
    if (busy || flow?.kind !== 'preview' || !flow.preview.expiresAtMs) return
    const { token, expiresAtMs } = flow.preview
    const expire = () => {
      if (tokenRef.current !== token || lock.current) return
      tokenRef.current = null
      cancelToken(token)
      setProblem('expired')
      setFlow({ kind: 'retry' })
    }
    const timer = window.setTimeout(expire, Math.max(0, expiresAtMs - Date.now()))
    return () => {
      window.clearTimeout(timer)
    }
  }, [busy, flow])

  const phase = flow?.kind
  useLayoutEffect(() => {
    if (busy) return
    if (phase === 'password') passwordRef.current?.focus({ preventScroll: true })
    else if (phase === 'preview' || phase === 'retry')
      closeRef.current?.focus({ preventScroll: true })
  }, [busy, phase])

  const finish = () => {
    restoreFocus.current = true
    setFlow(null)
  }

  const close = () => {
    if (lock.current) return
    cancelToken(tokenRef.current)
    tokenRef.current = null
    setProblem(null)
    finish()
  }

  const start = () => {
    if (lock.current) return false
    lock.current = true
    setProblem(null)
    setBusy(true)
    return true
  }

  const stop = () => {
    lock.current = false
    if (mounted.current) setBusy(false)
  }

  const openExport = () => {
    openedBy.current = 'export'
    setNotice(null)
    setProblem(null)
    setScope('all')
    setFlow({ kind: 'export' })
  }

  const chooseBackup = async () => {
    if (!start()) return
    openedBy.current = 'restore'
    setNotice(null)
    setFlow({ kind: 'choosing' })
    try {
      const selection = await commands.backupChooseRestore()
      if (!mounted.current) {
        cancelToken(selection?.token ?? null)
        return
      }
      if (selection) {
        tokenRef.current = selection.token
        setFlow({ kind: 'password', token: selection.token })
      } else {
        finish()
      }
    } catch (error) {
      if (mounted.current) {
        setProblem(errorKey(error))
        setFlow({ kind: 'retry' })
      }
    } finally {
      stop()
    }
  }

  const exportBackup = async (password: string) => {
    if (!start()) return
    try {
      const pending = commands.backupExport(scope, password)
      password = ''
      const result = await pending
      if (!mounted.current) return
      if (result.status === 'saved') {
        setNotice(
          t(
            result.excludedCount
              ? 'settings.backup.exportedWithExclusions'
              : 'settings.backup.exported',
            { count: result.itemCount, excluded: result.excludedCount },
          ),
        )
      }
      finish()
    } catch (error) {
      if (mounted.current) setProblem(errorKey(error))
    } finally {
      stop()
    }
  }

  const previewBackup = async (token: string, password: string) => {
    if (!start()) return
    try {
      const pending = commands.backupPreview(token, password)
      password = ''
      const preview = await pending
      if (!mounted.current || tokenRef.current !== token) {
        cancelToken(preview.token)
        return
      }
      tokenRef.current = preview.token
      setFlow({ kind: 'preview', preview })
    } catch (error) {
      if (!mounted.current) return
      const key = errorKey(error)
      setProblem(key)
      if (key !== 'passwordOrDamaged' && key !== 'invalidPassword') {
        tokenRef.current = null
        cancelToken(token)
        setFlow({ kind: 'retry' })
      }
    } finally {
      stop()
    }
  }

  const restoreBackup = async (token: string) => {
    if (tokenRef.current !== token || !start()) return
    tokenRef.current = null
    try {
      const result = await commands.backupRestore(token)
      if (!mounted.current) return
      setNotice(
        t('settings.backup.restored', {
          count: result.importedCount,
          skipped: result.duplicateCount,
        }),
      )
      finish()
      onImported()
    } catch (error) {
      cancelToken(token)
      if (mounted.current) {
        setProblem(errorKey(error))
        setFlow({ kind: 'retry' })
      }
    } finally {
      stop()
    }
  }

  const submitPassword = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (lock.current || (flow?.kind !== 'export' && flow?.kind !== 'password')) return
    const field = passwordRef.current
    const confirmation = confirmationRef.current
    if (!field) return
    const password = field.value
    const matches = flow.kind !== 'export' || confirmation?.value === password
    field.value = ''
    if (confirmation) confirmation.value = ''
    if (
      !password ||
      new TextEncoder().encode(password).byteLength > 256 ||
      (flow.kind === 'export' && (Array.from(password).length < 12 || !password.trim()))
    ) {
      setProblem('invalidPassword')
      field.focus()
      return
    }
    if (!matches) {
      setProblem('passwordMismatch')
      field.focus()
      return
    }
    if (flow.kind === 'export') void exportBackup(password)
    else void previewBackup(flow.token, password)
  }

  const msg = (key: string) => t('settings.backup.' + key)
  const exiting = flow?.kind === 'export'
  const preview = flow?.kind === 'preview' ? flow.preview : null
  const formOpen = flow?.kind === 'password' || exiting
  const formatDate = (ms: number | null) =>
    ms !== null && Number.isFinite(ms) && Math.abs(ms) <= 8_640_000_000_000_000
      ? new Intl.DateTimeFormat(i18n.resolvedLanguage, { dateStyle: 'medium' }).format(ms)
      : null
  const oldest = preview ? formatDate(preview.oldestAtMs) : null
  const newest = preview ? formatDate(preview.newestAtMs) : null

  return (
    <GlassCard surface="group" className="settings-surface settings-block">
      <div className="backup-heading">
        <h2>{msg('title')}</h2>
        <p className="settings-note">{msg('intro')}</p>
      </div>
      <div className="settings-actions backup-settings-actions">
        <GlassButton
          size="sm"
          variant="secondary"
          disabled={disabled || busy}
          ref={exportRef}
          aria-label={msg('export')}
          onClick={openExport}
        >
          <HugeiconsIcon icon={Upload01Icon} size={17} strokeWidth={1.9} aria-hidden="true" />
          {msg('export')}
        </GlassButton>
        <GlassButton
          size="sm"
          variant="secondary"
          disabled={disabled || busy}
          ref={restoreRef}
          aria-label={msg('restore')}
          onClick={() => void chooseBackup()}
        >
          <HugeiconsIcon icon={Download01Icon} size={17} strokeWidth={1.9} aria-hidden="true" />
          {msg('restore')}
        </GlassButton>
      </div>
      <p className="settings-note" role="status" aria-live="polite">
        {notice}
      </p>
      {flow ? (
        <GlassDialog
          title={msg(exiting ? 'export' : preview ? 'preview' : 'restore')}
          description={msg(
            flow.kind === 'export'
              ? 'exportDesc'
              : flow.kind === 'choosing'
                ? 'choosing'
                : flow.kind === 'preview'
                  ? 'previewDesc'
                  : flow.kind === 'password'
                    ? 'passwordDesc'
                    : 'retryDesc',
          )}
          icon={<HugeiconsIcon icon={Shield01Icon} size={18} strokeWidth={1.9} />}
          closeLabel={msg('cancel')}
          closeRef={closeRef}
          closeDisabled={busy}
          onClose={close}
          actions={
            formOpen ? (
              <NativeButton
                type="submit"
                form={baseId + '-form'}
                size="sm"
                disabled={busy}
                aria-label={msg(exiting ? 'saveFile' : 'authenticate')}
              >
                {msg(exiting ? 'saveFile' : 'authenticate')}
              </NativeButton>
            ) : preview ? (
              <NativeButton
                size="sm"
                disabled={busy || preview.wouldImportCount === 0}
                aria-label={msg('import')}
                onClick={() => void restoreBackup(preview.token)}
              >
                {msg('import')}
              </NativeButton>
            ) : flow.kind === 'retry' ? (
              <NativeButton
                size="sm"
                disabled={busy}
                aria-label={msg('reselect')}
                onClick={() => void chooseBackup()}
              >
                {msg('reselect')}
              </NativeButton>
            ) : null
          }
        >
          {formOpen ? (
            <form
              key={flow.kind}
              id={baseId + '-form'}
              className="backup-form"
              onSubmit={submitPassword}
              data-glass-skip=""
              autoComplete="off"
            >
              {exiting ? (
                <>
                  <div className="backup-form-field">
                    <p className="settings-label">{msg('scope')}</p>
                    <NativeTabs
                      label={msg('scope')}
                      className="backup-scope"
                      disabled={busy}
                      value={scope}
                      items={[
                        { value: 'all', label: msg('all') },
                        { value: 'pinned', label: msg('pinned') },
                      ]}
                      onChange={(next) => {
                        if (next === 'all' || next === 'pinned') setScope(next)
                      }}
                    />
                  </div>
                  <p className="orava-dialog-note">{msg('excluded')}</p>
                </>
              ) : null}
              <label className="backup-form-field settings-label" htmlFor={baseId + '-password'}>
                {msg('password')}
                <input
                  id={baseId + '-password'}
                  ref={passwordRef}
                  type="password"
                  maxLength={256}
                  autoComplete="off"
                  spellCheck={false}
                  autoCapitalize="none"
                  className="settings-field"
                  disabled={busy}
                  aria-describedby={exiting ? baseId + '-password-hint' : undefined}
                />
              </label>
              {exiting ? (
                <>
                  <label className="backup-form-field settings-label" htmlFor={baseId + '-repeat'}>
                    {msg('repeat')}
                    <input
                      id={baseId + '-repeat'}
                      ref={confirmationRef}
                      type="password"
                      maxLength={256}
                      autoComplete="off"
                      spellCheck={false}
                      autoCapitalize="none"
                      className="settings-field"
                      disabled={busy}
                    />
                  </label>
                  <p id={baseId + '-password-hint'} className="orava-dialog-note">
                    {msg('passwordHint')}
                  </p>
                </>
              ) : null}
            </form>
          ) : null}
          {preview ? (
            <>
              <dl className="settings-details backup-summary" aria-label={msg('preview')}>
                {[
                  ['scope', msg(preview.scope === 'pinned' ? 'pinned' : 'all')],
                  ['itemCount', preview.itemCount],
                  ['pinnedCount', preview.pinnedCount],
                  ['duplicateCount', preview.duplicateCount],
                  ['newCount', preview.wouldImportCount],
                  ...(oldest !== null && newest !== null
                    ? [['dateRange', oldest === newest ? oldest : oldest + ' – ' + newest]]
                    : []),
                ].map(([key, value]) => (
                  <div key={key}>
                    <dt>{msg(String(key))}</dt>
                    <dd>{value}</dd>
                  </div>
                ))}
              </dl>
              {preview.wouldImportCount === 0 ? (
                <p className="orava-dialog-note">{msg('nothingToImport')}</p>
              ) : null}
            </>
          ) : null}
          {busy && flow.kind !== 'choosing' ? (
            <p className="orava-dialog-note" role="status">
              {msg(exiting ? 'saving' : preview ? 'importing' : 'authenticating')}
            </p>
          ) : null}
          {problem ? (
            <p role="alert" className="backup-dialog-error">
              {msg('errors.' + problem)}
            </p>
          ) : null}
        </GlassDialog>
      ) : null}
    </GlassCard>
  )
}
