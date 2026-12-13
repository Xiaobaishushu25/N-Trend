/**
 * Read `[data-instance-id]` order mutated by SortableJS and restore DOM nodes
 * back to Vue's current expected order before updating reactive store state.
 */
export function extractAndRestoreInstanceOrder(
  container: HTMLElement,
  itemSelector: string,
  currentIds: string[],
  beforeAnchor: ChildNode | null = null,
): string[] {
  const nodes = [...container.querySelectorAll<HTMLElement>(itemSelector)]
  const newOrder: string[] = []
  const byId = new Map<string, HTMLElement>()
  for (const node of nodes) {
    const id = node.getAttribute('data-instance-id') ?? ''
    if (!id) continue
    if (!byId.has(id)) {
      byId.set(id, node)
      newOrder.push(id)
    } else {
      node.remove()
    }
  }
  for (const id of currentIds) {
    const node = byId.get(id)
    if (node) {
      container.insertBefore(node, beforeAnchor)
    }
  }
  return newOrder
}
