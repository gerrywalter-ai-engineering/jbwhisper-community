/**
 * JBWhisper Community Edition.
 *
 * The open-source build: Interview Practice on your own OpenAI or OpenRouter
 * key, and the live avatar on your own free Kaggle GPU. Training, the Live
 * interview modes and Phone Connection come with JBWhisper Pro (the Essentials
 * plan on JobBlynt) and are shown greyed out with the way there.
 *
 * Every lock shown here is also enforced in Rust (`src-tauri/src/edition.rs`).
 */
import { invoke } from '@tauri-apps/api/core';

/** This build is the Community Edition. */
export const COMMUNITY = true;

/** The line every greyed-out feature carries. */
export const PRO_LINE = 'Comes with JBWhisper Pro — switch to the Essentials plan on JobBlynt.';

/** The permission that unlocks the live avatar once a Kaggle token is saved. */
export const AVATAR_PERMISSION = 'avatar.kaggle';

export interface CommunityStatus {
  community: boolean;
  proUrl: string;
  kaggleReady: boolean;
  openaiKey: boolean;
  openrouterKey: boolean;
}

export const communityApi = {
  status: () => invoke<CommunityStatus>('community_status'),
  setKaggleToken: (token: string) => invoke<CommunityStatus>('set_kaggle_token', { token }),
  removeKaggleToken: () => invoke<CommunityStatus>('remove_kaggle_token'),
  /** Opens jobblynt.com/jobblynt/jbwhisper/ in the browser. */
  openPro: () => invoke<void>('open_jobblynt', { target: 'pro' }),
};
