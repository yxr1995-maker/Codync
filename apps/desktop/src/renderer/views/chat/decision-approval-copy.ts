import { resolvedLanguage, type AppLanguage } from '@shared/l10n'

type ApprovalLanguage = Exclude<AppLanguage, 'system'>

const phrases: Record<string, Record<ApprovalLanguage, string>> = {
  Risk: {
    en: 'Risk', zh: '风险', 'zh-Hant': '風險', ja: 'リスク', ko: '위험', fr: 'Risque', de: 'Risiko', es: 'Riesgo', 'pt-BR': 'Risco', ru: 'Риск', it: 'Rischio',
  },
  Action: {
    en: 'Action', zh: '操作', 'zh-Hant': '操作', ja: '操作', ko: '작업', fr: 'Action', de: 'Aktion', es: 'Acción', 'pt-BR': 'Ação', ru: 'Действие', it: 'Azione',
  },
  Target: {
    en: 'Target', zh: '目标', 'zh-Hant': '目標', ja: '対象', ko: '대상', fr: 'Cible', de: 'Ziel', es: 'Destino', 'pt-BR': 'Destino', ru: 'Цель', it: 'Obiettivo',
  },
  Summary: {
    en: 'Summary', zh: '摘要', 'zh-Hant': '摘要', ja: '要約', ko: '요약', fr: 'Résumé', de: 'Zusammenfassung', es: 'Resumen', 'pt-BR': 'Resumo', ru: 'Краткое описание', it: 'Riepilogo',
  },
  Details: {
    en: 'Details', zh: '详情', 'zh-Hant': '詳情', ja: '詳細', ko: '상세 정보', fr: 'Détails', de: 'Details', es: 'Detalles', 'pt-BR': 'Detalhes', ru: 'Подробности', it: 'Dettagli',
  },
  Rollback: {
    en: 'Rollback', zh: '回滚', 'zh-Hant': '復原', ja: 'ロールバック', ko: '롤백', fr: 'Retour arrière', de: 'Rollback', es: 'Reversión', 'pt-BR': 'Reversão', ru: 'Откат', it: 'Ripristino',
  },
  Evidence: {
    en: 'Evidence', zh: '证据', 'zh-Hant': '證據', ja: '根拠', ko: '근거', fr: 'Éléments de preuve', de: 'Nachweise', es: 'Evidencia', 'pt-BR': 'Evidências', ru: 'Подтверждения', it: 'Prove',
  },
  Low: {
    en: 'Low', zh: '低', 'zh-Hant': '低', ja: '低', ko: '낮음', fr: 'Faible', de: 'Niedrig', es: 'Bajo', 'pt-BR': 'Baixo', ru: 'Низкий', it: 'Basso',
  },
  Medium: {
    en: 'Medium', zh: '中', 'zh-Hant': '中', ja: '中', ko: '중간', fr: 'Moyen', de: 'Mittel', es: 'Medio', 'pt-BR': 'Médio', ru: 'Средний', it: 'Medio',
  },
  High: {
    en: 'High', zh: '高', 'zh-Hant': '高', ja: '高', ko: '높음', fr: 'Élevé', de: 'Hoch', es: 'Alto', 'pt-BR': 'Alto', ru: 'Высокий', it: 'Alto',
  },
  Critical: {
    en: 'Critical', zh: '严重', 'zh-Hant': '嚴重', ja: '重大', ko: '치명적', fr: 'Critique', de: 'Kritisch', es: 'Crítico', 'pt-BR': 'Crítico', ru: 'Критический', it: 'Critico',
  },
  'Durable signoff · stays pending across restarts': {
    en: 'Durable signoff · stays pending across restarts', zh: '持久签字 · 重启后仍保持待处理', 'zh-Hant': '持久簽核 · 重新啟動後仍維持待處理', ja: '永続的な承認 · 再起動後も保留されます', ko: '지속 승인 · 재시작 후에도 대기 상태로 유지', fr: 'Approbation durable · reste en attente après redémarrage', de: 'Dauerhafte Freigabe · bleibt nach Neustarts ausstehend', es: 'Aprobación persistente · sigue pendiente tras reiniciar', 'pt-BR': 'Aprovação durável · continua pendente após reiniciar', ru: 'Постоянное согласование · остаётся ожидающим после перезапуска', it: 'Approvazione persistente · resta in sospeso dopo il riavvio',
  },
}

export function decisionApprovalCopy(key: string, preference: AppLanguage, system: string): string {
  return phrases[key]?.[resolvedLanguage(preference, system)] ?? key
}
