import { activityDayAge } from "./activityWindow"

/**
 * The ordering and grouping half of an activity list, as pure functions over
 * anything that carries a timestamp and a stable key.
 *
 * Generic on purpose: nothing here knows what an item describes.
 */

/** The minimum an item must carry to take a place in the list. */
export interface ActivityFeedItem {
  /** ISO timestamp the item sorts and buckets by. */
  at: string
  /** True when the item belongs in the active group. */
  isActive: boolean
  /** Stable React identity — never the timestamp, which moves under live rows. */
  key: string
}

/** One display group. */
export interface ActivityDayGroup<T> {
  label: string
  items: T[]
}

/**
 * Parse a timestamp to epoch millis for sorting. An item whose real time is
 * unknown carries an empty or otherwise unparseable timestamp; treat those as
 * oldest so they sort to the bottom deterministically, instead of producing
 * NaN comparisons that scramble the order.
 */
function atMs(at: string): number {
  const ms = new Date(at).getTime()
  return Number.isNaN(ms) ? -Infinity : ms
}

/** Newest first, without mutating the input. */
export function newestFirst<T extends ActivityFeedItem>(items: readonly T[]): T[] {
  return [...items].sort((a, b) => {
    const x = atMs(b.at)
    const y = atMs(a.at)
    return x < y ? -1 : x > y ? 1 : 0
  })
}

/** How a day bucket names itself. */
export function activityDayLabel(age: number): string {
  return age === 0 ? "Today" : age === 1 ? "Yesterday" : `${age} days ago`
}

/**
 * Put active items first. Then group the other items by calendar day.
 *
 * The function keeps active items outside the calendar window. It drops other
 * items when their timestamps are outside the window or are not valid.
 */
export function groupActivityByDay<T extends ActivityFeedItem>(
  items: readonly T[],
  { days, now = new Date() }: { days: number; now?: Date },
): ActivityDayGroup<T>[] {
  const byAge = new Map<number, T[]>()
  for (const item of items) {
    const age = item.isActive ? -1 : activityDayAge(item.at, now)
    if (age === null || (!item.isActive && age >= days)) continue
    const group = byAge.get(age)
    if (group) group.push(item)
    else byAge.set(age, [item])
  }
  return [...byAge]
    .sort(([left], [right]) => left - right)
    .map(([age, dayItems]) => ({
      label: age === -1 ? "Active" : activityDayLabel(age),
      items: newestFirst(dayItems),
    }))
}

/** How many items the grouped list will actually render. */
export function countGroupedItems<T>(groups: readonly ActivityDayGroup<T>[]): number {
  return groups.reduce((count, group) => count + group.items.length, 0)
}
