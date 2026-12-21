class MeridianFlow < Formula
  desc "Meridian Flow local CLI runner daemon and process holder"
  homepage "https://meridianflow.app"
  version "0.1.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/haowjy/meridian-cli/releases/download/meridian-flow-v#{version}/meridian-flow-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_AARCH64_APPLE_DARWIN_SHA256"
    end

    on_intel do
      url "https://github.com/haowjy/meridian-cli/releases/download/meridian-flow-v#{version}/meridian-flow-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_X86_64_APPLE_DARWIN_SHA256"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/haowjy/meridian-cli/releases/download/meridian-flow-v#{version}/meridian-flow-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_X86_64_UNKNOWN_LINUX_GNU_SHA256"
    end
  end

  def install
    bin.install "meridian-flow"
    bin.install "meridian-hold"
  end

  service do
    run [opt_bin/"meridian-flow", "daemon"]
    environment_variables MERIDIAN_FLOW_NO_AUTO_UPDATE: "1"
    keep_alive true
    log_path var/"log/meridian-flow.log"
    error_log_path var/"log/meridian-flow.err.log"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/meridian-flow --version")
  end
end
