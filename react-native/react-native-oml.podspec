require 'json'

package = JSON.parse(File.read(File.join(__dir__, 'package.json')))

Pod::Spec.new do |s|
  s.name           = 'react-native-oml'
  s.version        = package['version']
  s.summary        = package['description']
  s.license        = package['license']
  s.authors        = 'Open Model Link contributors'
  s.homepage       = 'https://github.com/mimshavandi/open-model-link'
  s.platforms      = { :ios => '15.1' }
  s.swift_version  = '5.9'
  s.source         = { :path => '.' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'

  # ios/vendor is filled by prepare-ios.sh: the Swift package's sources, the generated
  # interface, and the Rust library built for iOS devices and the Simulator.
  s.source_files = 'ios/**/*.swift'
  s.vendored_frameworks = 'ios/vendor/OmlClientFFI.xcframework'
  s.frameworks = 'SystemConfiguration', 'Security', 'Network'
  s.libraries = 'resolv'
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
end
