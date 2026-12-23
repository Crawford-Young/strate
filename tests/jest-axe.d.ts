// Just what the tests use. @types/jest-axe would pull Jest's globals into every file tsc checks.
declare module 'jest-axe' {
  export function axe(element: Element): Promise<{
    passes: unknown[]
    violations: { id: string; nodes: { html: string }[] }[]
  }>
}
