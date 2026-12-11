import { useTranslation } from 'react-i18next'

export function Settings() {
  const { t } = useTranslation()

  return (
    <main className="flex min-h-screen flex-col gap-[var(--space-2)] bg-bg-app-solid p-[var(--space-6)] text-text-primary">
      <h1 className="text-[length:var(--text-lg)] leading-[var(--leading-lg)] font-semibold">
        {t('settings.title')}
      </h1>
      <p className="text-[length:var(--text-base)] leading-[var(--leading-base)] text-text-secondary">
        {t('settings.placeholder')}
      </p>
    </main>
  )
}
