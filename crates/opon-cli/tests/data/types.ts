// More of TypeScript's erasable syntax, compared with Node.
import type Foo from 'nowhere'; import type { Bar } from './nowhere.ts'; export type { Bar };
declare const ambient: number; declare function df(): void; declare module 'x' { export const y: 1 } declare global { interface Window { a: 1 } }
abstract class A<T = {}> implements Iterable<T> { static readonly s: number = 1; protected x?: T; y!: string; constructor(z?: number); constructor(z?: any) { } *[Symbol.iterator](): Iterator<T> {} get g(): this { return this } toString(this: A<T>): string { return `A${(this.g as unknown as { s?: 1 })?.s ?? '-'}` } }
class B extends A<Map<string, Array<number>>> { private accessorLike = ['a'] as const; m = (a?: number, ...r: string[]): a is number => !!a && r.length > 0; }
type Fn = typeof import('fs'); type M = { [K in keyof A]?: A[K] extends infer U ? U : never }; function over(a: string): string; function over(a: any): any { return a }
const g = async <T extends object>(x: T): Promise<T> => x, h = function <T>(this: any, a: T): asserts a is NonNullable<T> {}; let u: unique symbol | `a${string}` | [a: string, b?: number, ...c: 1[]] | (new () => A) | undefined;
for (const x of [1, 2] as const) { if (x < 2 && x > 0) console.log(x as number satisfies number) } label: for (;;) break label;
console.log(String(new B()), over('z') as string, (await g({ q: 1 }))!.q, u, [..."ab"].map((c): string => c + c), new Array<number>(2).length, B.name, f<string>`t`, 1);
function f<T>(s: TemplateStringsArray): T { return s[0] as T } export default class<T> { v: T | null = null } export { g as "str name" }; let v = a1 ? (b1): number => b1 : (c1: number) => c1; var a1, b1; console.log(typeof v, (x => x satisfies any)(3));
