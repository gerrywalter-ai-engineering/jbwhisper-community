/**
 * Entry point for every window.
 *
 * All three windows share one bundle and are told apart by the `?window=` query
 * parameter the backend gives them. The kind is stamped onto the document so
 * CSS can strip the page background for the transparent overlays.
 */

import React from 'react';
import ReactDOM from 'react-dom/client';

import { currentWindowKind } from './lib/overlay';
import { Answer } from './windows/Answer';
import { Avatar } from './windows/Avatar';
import { AuthGate } from './windows/AuthGate';
import { MainWindow } from './windows/MainWindow';
import { Ticker } from './windows/Ticker';
// The JobBlynt typefaces, bundled rather than fetched: the app works offline and
// its content security policy only allows fonts from itself.
import '@fontsource-variable/archivo/wght.css';
import '@fontsource/ibm-plex-mono/400.css';
import '@fontsource/ibm-plex-mono/500.css';
import './styles.css';
import './overlay.css';

const container = document.getElementById('root');
if (!container) {
  throw new Error('index.html is missing #root');
}

const kind = currentWindowKind();
document.documentElement.dataset['window'] = kind;

// Only the main window is gated. The overlays belong to a session that is
// already running, and a login form has no business appearing on a transparent
// always-on-top panel in the middle of an interview.
const view = {
  main: (
    <AuthGate>
      <MainWindow />
    </AuthGate>
  ),
  ticker: <Ticker />,
  answer: <Answer />,
  avatar: <Avatar />,
}[kind];

ReactDOM.createRoot(container).render(<React.StrictMode>{view}</React.StrictMode>);
