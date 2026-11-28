/**
 * The reasoning behind a panel, kept out of the way.
 *
 * Inside a training card it joins the card's own hint overlay (the "i" beside
 * the title), so a card has one place for its explanations. Anywhere else it is
 * a hint of its own.
 */

import type { JSX, ReactNode } from 'react';

import { Hint, intoSlot, useHintSlot } from './Hint';

export function About({
  label = 'About this',
  children,
}: {
  label?: string;
  children: ReactNode;
}): JSX.Element | null {
  const slot = useHintSlot();
  if (slot) return <>{intoSlot(slot, <span className="hint__about">{children}</span>)}</>;
  return (
    <span className="about-inline">
      <Hint label={label}>{children}</Hint>
    </span>
  );
}
