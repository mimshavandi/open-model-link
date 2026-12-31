import { requireOptionalNativeModule } from 'expo';

import { createOml, type NativeOml } from './api';

export * from './api';

/**
 * Open Model Link for this app. The native part exists on iOS only: everywhere else
 * `isAvailable()` is false and every other call fails with the code `unavailable`.
 */
const oml = createOml(requireOptionalNativeModule<NativeOml>('OmlClient'));

export default oml;
