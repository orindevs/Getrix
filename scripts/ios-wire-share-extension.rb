#!/usr/bin/env ruby
# Wire the Getrix iOS Share Extension into the Tauri-generated Xcode
# project. Run on macOS after `cargo tauri ios init`, before building:
#   gem install xcodeproj
#   ruby scripts/ios-wire-share-extension.rb
# Idempotent: re-running replaces the extension target wiring.
# The extension only hands a shared URL to the app via getrix://add;
# the app enforces ios-safe rules (direct/archive only) and fetches
# thumbnail/details itself. No App Group, no downloading in extension.
require "xcodeproj"
require "fileutils"

root = File.expand_path("..", __dir__)
apple_dir = File.join(root, "app/src-tauri/gen/apple")
ext_src = File.join(root, "app/src-tauri/gen/apple-share-extension")
project_path = Dir[File.join(apple_dir, "*.xcodeproj")].first
abort "no .xcodeproj under #{apple_dir} — run `cargo tauri ios init` first" unless project_path

project = Xcodeproj::Project.open(project_path)
app_target = project.targets.find { |t| t.symbol_type == :application } ||
             project.targets.first
abort "no app target found" unless app_target

ext_name = "GetrixShare"
# Remove any previous wiring so re-runs stay clean.
project.targets.select { |t| t.name == ext_name }.each do |old|
  app_target.dependencies.reject! { |d| d.target == old }
  app_target.copy_files_build_phases.each do |phase|
    phase.files.select { |f| f.display_name.include?(ext_name) }
         .each { |f| phase.remove_build_file(f) }
  end
  old.remove_from_project
end

ext_target = project.new_target(:app_extension, ext_name, :ios, "15.0")
group = project.main_group.find_subpath(ext_name, true)
group.set_source_tree("SOURCE_ROOT")
# Sources live outside gen/apple; reference by absolute path so the
# generated project can be regenerated without copying files.
%w[ShareViewController.swift Info.plist PrivacyInfo.xcprivacy].each do |name|
  ref = group.new_reference(File.join(ext_src, name))
  ref.source_tree = "<absolute>"
  if name.end_with?(".swift")
    ext_target.add_file_references([ref])
  elsif name.end_with?(".xcprivacy")
    ext_target.resources_build_phase.add_file_reference(ref, true)
  end
end

ext_target.build_configurations.each do |config|
  s = config.build_settings
  s["PRODUCT_BUNDLE_IDENTIFIER"] = "com.getrix.orin.share"
  s["PRODUCT_NAME"] = ext_name
  s["INFOPLIST_FILE"] = File.join(ext_src, "Info.plist")
  s["GENERATE_INFOPLIST_FILE"] = "NO"
  s["MARKETING_VERSION"] = "1.0.3"
  s["CURRENT_PROJECT_VERSION"] = "1000003"
  s["IPHONEOS_DEPLOYMENT_TARGET"] = "15.0"
  s["TARGETED_DEVICE_FAMILY"] = "1,2"
  s["SWIFT_VERSION"] = "5.0"
  s["CODE_SIGN_STYLE"] = "Automatic"
  s["SKIP_INSTALL"] = "YES"
  s["ENABLE_DEBUG_DYLIB"] = "NO"
  s["ENABLE_PREVIEWS"] = "NO"
end

app_target.add_dependency(ext_target)
embed = app_target.copy_files_build_phases.find { |p| p.name == "Embed App Extensions" } ||
        app_target.new_copy_files_build_phase("Embed App Extensions")
embed.symbol_dst_subfolder_spec = :plug_ins
build_file = embed.add_file_reference(ext_target.product_reference, true)
build_file.settings = { "ATTRIBUTES" => ["RemoveHeadersOnCopy"] }

project.save
puts "wired #{ext_name} (com.getrix.orin.share) into #{File.basename(project_path)}"
