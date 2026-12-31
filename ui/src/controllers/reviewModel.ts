import type { ReviewFeedbackItem, ReviewPromptPattern, ReviewReport } from '../types';

export type ReviewSectionFilter = 'all' | 'corrections' | 'duplicates' | 'prompts' | 'feedback';

export interface PromoteMemoryDraft {
  fingerprint: string;
  project_id: string;
  memory_type: string;
  title: string;
  summary: string;
  content: string;
}

export function reviewBadgeCount(report: ReviewReport | null): number {
  if (!report) return 0;
  return report.counts.total_all;
}

export function hasAnyReviewItems(report: ReviewReport | null): boolean {
  if (!report) return false;
  return (
    report.corrections.length > 0 ||
    report.duplicates.length > 0 ||
    report.recurring_prompts.length > 0 ||
    report.feedback.length > 0
  );
}

export function draftFromPromptPattern(pattern: ReviewPromptPattern): PromoteMemoryDraft {
  const lead = pattern.examples[0]?.excerpt ?? pattern.suggested_title;
  const bullets = pattern.examples
    .map((ex) => `- (${ex.client}) ${ex.excerpt}`)
    .join('\n');
  return {
    fingerprint: pattern.fingerprint,
    project_id: pattern.project_id,
    memory_type: 'preference',
    title: pattern.suggested_title || lead,
    summary: lead,
    content: `Observed across ${pattern.session_count} sessions:\n${bullets}`,
  };
}

export function draftFromFeedbackItem(item: ReviewFeedbackItem): PromoteMemoryDraft {
  return {
    fingerprint: item.fingerprint,
    project_id: item.project_id,
    memory_type: 'preference',
    title: item.suggested_title || item.excerpt,
    summary: item.excerpt,
    content: item.excerpt,
  };
}

export function validatePromoteDraft(draft: PromoteMemoryDraft): string | null {
  if (!draft.project_id.trim()) return 'Choose a project for this memory.';
  if (!draft.title.trim()) return 'Title is required.';
  if (!draft.summary.trim()) return 'Summary is required.';
  if (!draft.content.trim()) return 'Details are required.';
  return null;
}
