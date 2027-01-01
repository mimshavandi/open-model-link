// What this package uses of expo, for the type check in this repository,
// where Expo is not installed. An app uses the real package.
export function requireOptionalNativeModule<T = unknown>(name: string): T | null;
