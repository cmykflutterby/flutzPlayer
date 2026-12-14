<#
.SYNOPSIS
    Fetches and verifies the NSF test fixtures listed in design-docs/nsf-imp/nsf-fixture-matrix.md.

.DESCRIPTION
    Downloads CPU/APU test ROMs (christopherpow/nes-test-roms), 6502 bus-cycle cases
    (SingleStepTests), nestest.log (qmtpro), NSF2 and chip calibration NSFs
    (bbbradsmith/nes-audio-tests) and real-world chip/PAL NSFs
    (nsf.joshw.info 7z archives, extracted with Windows tar) into _local/nsf-tests/<source>/.
    Every file is SHA-256 verified; any mismatch fails the script. Files already present with
    the right hash are skipped.

    Human-provided examples in _local/nsf-examples/ are never downloaded or modified. They are
    verified when present: a mismatch fails, a missing file only warns.

.PARAMETER OutputDir
    Fixture root. Default: <repo>/_local/nsf-tests.

.PARAMETER ExamplesDir
    Human-provided examples. Default: <repo>/_local/nsf-examples.

.PARAMETER CollectionDir
    Central local NSF collection. Verified fetched NSFs go to fetched/<source>/ and the
    examples to examples/. Files are only ever added, never removed or overwritten (probes add
    generated NSFs under generated/). Default: <repo>/_local/nsf-collection.

.PARAMETER ListOnly
    Print the fixture list and exit.

.PARAMETER Check
    Verify only; report missing or mismatched files and fail if any. No downloads.
#>
[CmdletBinding()]
param(
    [string]$OutputDir,
    [string]$ExamplesDir,
    [string]$CollectionDir,
    [switch]$ListOnly,
    [switch]$Check
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest

$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $OutputDir) { $OutputDir = Join-Path $RepoRoot '_local/nsf-tests' }
if (-not $ExamplesDir) { $ExamplesDir = Join-Path $RepoRoot '_local/nsf-examples' }
if (-not $CollectionDir) { $CollectionDir = Join-Path $RepoRoot '_local/nsf-collection' }
$OutputDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
$ExamplesDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ExamplesDir)

$TestRomsCommit = '95d8f621ae55cee0d09b91519a8989ae0e64753b'
$AudioTestsCommit = '99ef107f3f3ffe19f72937507ca0820a4f5c34cd'
$ProcessorTestsCommit = 'bb11756436da8fd16cce86aef63dc6725f48836f'
$TestRomsBase = "https://raw.githubusercontent.com/christopherpow/nes-test-roms/$TestRomsCommit"
$AudioTestsBase = "https://raw.githubusercontent.com/bbbradsmith/nes-audio-tests/$AudioTestsCommit/build"
$ProcessorTestsBase = "https://raw.githubusercontent.com/SingleStepTests/ProcessorTests/$ProcessorTestsCommit/6502/v1"
$NesProcessorTestsBase = "https://raw.githubusercontent.com/SingleStepTests/ProcessorTests/$ProcessorTestsCommit/nes6502/v1"
$JoshwBase = 'https://nsf.joshw.info'

# tr: path relative to the nes-test-roms root -> SHA-256.
$testRoms = [ordered]@{
    'other/nestest.nes'                                     = 'f67d55fd6b3cf0bad1cc85f1df0d739c65b53e79cecb7fea8f77ec0eadab0004'
    'instr_test-v5/rom_singles/01-basics.nes'               = '4dd1cdd406bc3f747972e7da314ce8ca89321eb7a836c1ced569ee54ae44a384'
    'instr_test-v5/rom_singles/02-implied.nes'              = '1c4d4fa130cf6feebc072543a5cd3627ae71063b56b08642bf43e9a6c6f44996'
    'instr_test-v5/rom_singles/03-immediate.nes'            = '6f7ad8ff31c762c37deaee0f323df03eb94025cf1f3b0343ebe6fe567da0e943'
    'instr_test-v5/rom_singles/04-zero_page.nes'            = '7a8feada4bb4460250c8f05401e5d728878bbe71956756d0b11d488e57eb12fd'
    'instr_test-v5/rom_singles/05-zp_xy.nes'                = '767f422dc4e651e331456b207f7c6d60d19329fde0c0827e83591dbd91ae5e23'
    'instr_test-v5/rom_singles/06-absolute.nes'             = '98df36dc4fcc4f37d9eb0539c71283020776b1e5dc6a6ce58671739a8d6534af'
    'instr_test-v5/rom_singles/07-abs_xy.nes'               = '9ff58d77d8d384cc918fcd3ed877898c5e7330cd475ed2dafb11cbe80ff32eff'
    'instr_test-v5/rom_singles/08-ind_x.nes'                = '2ec6f5d4a8caee5d8295cebe563f203c26ea9bc05f1dbc967feb88f5dc4f261f'
    'instr_test-v5/rom_singles/09-ind_y.nes'                = '0fbc8b228d5daa83a4a083bf87ae3a61b5247ebdd91a6b91c8cf8c42784804ac'
    'instr_test-v5/rom_singles/10-branches.nes'             = '63ab768e88931db6f7dfcfafe43d5e29ebc3dcb80da8fc7fcda8c930f34aef54'
    'instr_test-v5/rom_singles/11-stack.nes'                = 'c534191fe3ea4c8940944fda98dd58eb42710268d453f97e8e2c4ae7f15f9cdb'
    'instr_test-v5/rom_singles/12-jmp_jsr.nes'              = 'f5b4652690fc04e6b573a2b3b54a29407ad0615d3c264e7cb618b6694b50de55'
    'instr_test-v5/rom_singles/13-rts.nes'                  = 'b711d25bc55585c252046a1304a0bc64c13cacce7c96a1bac5c8e91f9fc2597f'
    'instr_test-v5/rom_singles/14-rti.nes'                  = 'f084b00605be1840946b53935032581e68abe1bb24479942751cfe46ddfcb280'
    'instr_test-v5/rom_singles/15-brk.nes'                  = 'da7ae9a191c4483b540771e15b1f6f18df68f1d1ecd717b59ea8b1ee3596ec3e'
    'instr_test-v5/rom_singles/16-special.nes'              = '7d03410b61784e49920901e84b00a4f31a19078391f20005c6fac9036d2190f7'
    'instr_timing/rom_singles/1-instr_timing.nes'           = 'e260068839fe3d0402376e97e4ee15f5790ee77c701fd0700bba057527910222'
    'instr_timing/rom_singles/2-branch_timing.nes'          = '0afaa393f375844ab98834c1ecba7fa6d8c44880c8b6e738936d0f04a84c8538'
    'instr_misc/rom_singles/01-abs_x_wrap.nes'              = '892e892b3b5d3526913b5491252f628d987baf44509dd28a7d109efc8a16bacc'
    'instr_misc/rom_singles/02-branch_wrap.nes'             = '2e535f572a16ab0e27bf6e076de6aaa2a9885c9ae1b02acda7853810529b24c5'
    'instr_misc/rom_singles/03-dummy_reads.nes'             = '9210b8a274c060e0abf9cf7a9f4a140598a8fa01ce852b0a9aef500c9728e822'
    'instr_misc/rom_singles/04-dummy_reads_apu.nes'         = '3e4e974a57b82247861576bc855b589fa6d00291ec159f79795c9e3f50c39fef'
    'cpu_interrupts_v2/rom_singles/1-cli_latency.nes'       = 'e402d36118f77dcbbe8ddca90c15fc76a46bcb30b25cb028c383e4a621de5fc0'
    'cpu_interrupts_v2/rom_singles/2-nmi_and_brk.nes'       = '6e6bf6205930afcfebdc213c583df53986a688a8b36f8856b805ef4c1853e6eb'
    'cpu_interrupts_v2/rom_singles/3-nmi_and_irq.nes'       = '3008a9524d174a8aca562ff0361eba81da53e38cf1ebb5125322fe151f14d945'
    'cpu_interrupts_v2/rom_singles/4-irq_and_dma.nes'       = '6d7b4c1947ada64679af56cf0c227286b2408afe1747dfaa4dc7363d57ff87f6'
    'cpu_interrupts_v2/rom_singles/5-branch_delays_irq.nes' = 'f9e10b4a24d8f3cd3e51fb7457c72858aab96a6467fdbbd806d0661c2d32fdc7'
    'apu_test/rom_singles/1-len_ctr.nes'                    = 'aacf86c1d773badd11392e54506a43a06a3dd0b67a4c255909d1daf770a4a1e2'
    'apu_test/rom_singles/2-len_table.nes'                  = 'c002ff1483b4dfb36a6eb004d49739cd58a2dff16e0bac167d5a7c12235caeeb'
    'apu_test/rom_singles/3-irq_flag.nes'                   = 'dd888551665937391a2d691b1f96d1858316dbfce4951306146e9e396367f079'
    'apu_test/rom_singles/4-jitter.nes'                     = 'bff573d72d0f134fe307f0bb8b968b8d2ffdb85e8aadad9c152839068d6db32a'
    'apu_test/rom_singles/5-len_timing.nes'                 = '4d88f8cc0b21303dc151af4d0f4169d79284634a73082d7ea1ae5cfafedd1e46'
    'apu_test/rom_singles/6-irq_flag_timing.nes'            = 'fc1daff82dd1a49c7c1242392ffbf1c6f44fb70156868582117f2a844cc4dffd'
    'apu_test/rom_singles/7-dmc_basics.nes'                 = '547324867ee0ba2aa11401001d8d1288530aa4e0ecaaac1667ce79980a388ec1'
    'apu_test/rom_singles/8-dmc_rates.nes'                  = '5d9a79a505b37fa277cacc95a362f7e2a56e59ace7a698213d78432cc06a8867'
    'apu_reset/4015_cleared.nes'                            = 'ef83bc2831f0ddb9e563ac5cbcfa21b129f092911ef42adabae7d47b3e990d95'
    'apu_reset/4017_timing.nes'                             = '0e6072c6dcee98fb73dc7f3af2e48face78be300e8510515ed48dc75d15c1f13'
    'apu_reset/4017_written.nes'                            = '022bd3b45a733179d9a0a9bf0311d09ca81419d7e7434e6f559e42650b39616b'
    'apu_reset/irq_flag_cleared.nes'                        = 'e2435b213bf21065b7c9c645359500c1c860a7395d12d051232ab14dad1b0bb5'
    'apu_reset/len_ctrs_enabled.nes'                        = 'e05546cbfaa1414d9193b0212084b324ea6b13130af5f171a34c9e574f5ac373'
    'apu_reset/works_immediately.nes'                       = 'c750113762ee375319b1bfbf65c457875dbb194649d7e7b3594fba38eb8eefa1'
    'sprdma_and_dmc_dma/sprdma_and_dmc_dma.nes'             = 'db3199bc1b0bdc07a316b3ab999d8fd8bb361456d2154e364c132cb06a26a10f'
    'sprdma_and_dmc_dma/sprdma_and_dmc_dma_512.nes'         = '3789f5134b0561b4344e3f4ce08b4d2a416f67435e083917a80d87fdb9d3583c'
    'nes_instr_test/nsf_singles/01-implied.nsf'             = 'cf17aa0c2f40c5fca216c8bf55cc66f3117164d4b30e7a3b7db0759068e0a285'
    'nes_instr_test/nsf_singles/02-immediate.nsf'           = 'd39e39146efff54e97a86c842e8f6dcfc139a12d6f9aff95dd08d5e129d721be'
    'nes_instr_test/nsf_singles/03-zero_page.nsf'           = '2445b987a959fae714006c08766d69bcf47dbcb9b8df597b06ed977c8153c98e'
    'nes_instr_test/nsf_singles/04-zp_xy.nsf'               = 'fa40d6df05ec2e6f521ea762ace5e177753087be14190ae2c5b97add75587c0a'
    'nes_instr_test/nsf_singles/05-absolute.nsf'            = '7209b13b107ab6d3d90aa68042b9c0791cc96f69cf6cd90993b202c152a71032'
    'nes_instr_test/nsf_singles/06-abs_xy.nsf'              = 'ffaad2c325be2c286ba1f555d0370eb8a834bad6677c64e4a701e2378b8275aa'
    'nes_instr_test/nsf_singles/07-ind_x.nsf'               = '32771d87be97228682d32848f02027b97b46f09c113cbda638fbf899d1f5af73'
    'nes_instr_test/nsf_singles/08-ind_y.nsf'               = 'f4b66db0e9bf15ce540d4850f6203a0973ccd791ab7e579139a2eea2bdb55536'
    'nes_instr_test/nsf_singles/09-branches.nsf'            = '12a5930ed81e51ff7a688b885123651f147e10729baa427fdd43d4947151a08a'
    'nes_instr_test/nsf_singles/10-stack.nsf'               = 'c051de009d7502b43ce92680236faca8098cc689cfd5672baaf565526072549e'
    'nes_instr_test/nsf_singles/11-special.nsf'             = 'c5651881b8124d37f6741857149104bce46870beac64e474a153ed74ec21d113'
}

# at: file name under nes-audio-tests/build -> SHA-256.
$audioTests = [ordered]@{
    'nsf2_init_no_play.nsf'  = '23f6f5f36a05c353f3acc586854df028d529d34779fadf3d15d1f630c123c435'
    'nsf2_init_play.nsf'     = '1be4e8e63f1f9357d4507d96bcea28be53c5e62185e401c4417915c6dbb628e7'
    'nsf2_irq.nsf'           = 'daa4d72cd530094ac1458dcc94bc68c0c26141fd050422f24629d7eefda790cf'
    'nsf2_saw_song.nsf'      = '513d027beede4aff508eb9d8bcf729e784ac13fd297bfaa985e86fa5452c50cb'
    'nsf_init_y.nsf'         = 'e2d67f5774bf350b01265f1f452a74ab67cfc45620803e2ffea3b50763952f72'
    'db_apu.nsf'             = '2680d82095eac2831d940412194e737c1260eb67258394ae66533a537caee467'
    'dac_square.nsf'         = '0d78603719da8a0f1bf31e5775f9defcddd1805abdbe1450a865b59b1eac56c3'
    'dac_tnd0.nsf'           = 'c2d692b3276875197448800971cce1ceda7ec1a908d77770c9f45fc2a137aa19'
    'dac_tnd1.nsf'           = 'eea9f47bb7498b3eefbd3f574809d5743328339cab1fccb9a08f5fcc6864b69b'
    'dac_tnd2.nsf'           = '9c34e60eee0a8ef6c89c6117a186d0e3d0d87d765957ee4cce12a96dc03c7e29'
    'dac_tnd3.nsf'           = 'bda8ba07c058b8e59e435a0ef35c34d82ffe71f94e6c98978ec4697fcc5e4b51'
    'tri_silence.nsf'        = 'fd6c471a833d1e3ea5b3cfb3f5f9ad449603798fada624151a515fabcf9f77cc'
    'db_vrc6.nsf'            = '83e036ec530b2304c8c097ec187895c2f93c4fc59e9b99f10b2a26fd54b7f0e0'
    'db_vrc7.nsf'            = '6f5f46ecc3a37f6d8ee0ef470f8ff4a871280f1b86c6eb92b670e77a806e9bd0'
    'test_vrc7.nsf'          = '64f76f0d1c17acb33be617e45100718c8f779ca16af8c161f58f288d9df3c543'
    'patch_vrc7.nsf'         = 'a135c3a39c29b4f3992348bea45113062b6a721d71fb0c84bc71c226fe48817c'
    'clip_vrc7.nsf'          = '8eb07ae4649547f398e77fc0af8e03cfc622e6276663d46c57514d37b1e652f5'
    'noise_vrc7.nsf'         = 'f169640f9e65e5ac2ac69a6c6c03afc82e368886fc020c82e9c88b72a2829bc1'
    'db_fds.nsf'             = 'd73ea8a4588cfa9449218b098c7b2b2b0a91cdcceea31595bca43a55afccda32'
    'db_mmc5.nsf'            = '1f99890371b89e62049fb43c4902289e1f3d3f28459816a5e4c2cfd7e4cf57a5'
    'db_n163.nsf'            = 'a12db3d14dc64b0ba1b4f6005d2ba0c76e74389c46aa5cb43dceb5b51f157848'
    'test_n163_longwave.nsf' = '40a9ec0f039f122ccd5d4c73653cdaf49c89eae9ca6f90dba96795a021aae9b3'
    'db_5b.nsf'              = '59d54477c478f1c2c35ae8b9b17f1cfe40393bc000084ee421543f59f6d5744d'
    'clip_5b.nsf'            = 'dbdb2aa44e59a4fdfd298f5ef6625c89d6569bd9e5afea9517a3702c7ebb9c48'
    'envelope_5b.nsf'        = '1dd4a0ba7cfaa81d8388c253e959414a771456075a14a317623715eb9db746c7'
    'noise_5b.nsf'           = '4946c3305e309e3344fad82b7ff7832ccc1b25ff5e67339dd04cb694f9d42c81'
    'phase_5b.nsf'           = '2a73b9f735c9e1dc672232f874d74711ae23cc8a7f243c44dfa7484114952f70'
    'sweep_5b.nsf'           = 'f7f61246a7b31341889b21d79b56ca1c6afe359ab08e39dcc418688633c6f8e8'
}

# jw: archive path on nsf.joshw.info, extracted .nsf name, archive and NSF SHA-256.
$joshw = @(
    @{ Archive     = 'm/Mouryou Senki Madara (1990-03-30)(-)(Konami)[NES].7z'
       Nsf         = 'Mouryou Senki Madara (1990-03-30)(-)(Konami).nsf'
       ArchiveHash = 'a3631be10bc0235c25def6a0e6ed9e8f4ddcec5b8b0d647cfc201ccfb1cad840'
       NsfHash     = 'f0f8429d676839f51ea2a647629c0f6f268297c66b8bc87e5be529bc6ce76c51' }
    @{ Archive     = 'l/Lagrange Point (VRC7)(1991-04-26)(-)(Konami)[NES].7z'
       Nsf         = 'Lagrange Point (VRC7)(1991-04-26)(-)(Konami).nsf'
       ArchiveHash = '01a5bdcb81344b1d9c6d26cfbe1e6b8037c6623adf3641b18c7ecc19e82b3b4f'
       NsfHash     = 'e48af04907a73b9f29a9d58f2b0b8f79974e1e2ea0ab598ed715631617ccbceb' }
    @{ Archive     = 'z/Zelda no Densetsu - The Hyrule Fantasy (1986-02-21)(Nintendo EAD)(Nintendo)[FDS].7z'
       Nsf         = 'Zelda no Densetsu - The Hyrule Fantasy (FDS)(1986-02-21)(Nintendo EAD)(Nintendo).nsf'
       ArchiveHash = '88ac0dd0ea0de6b860a39a33d2527828753e8ca968cb9d5e04d285aeb0f70b57'
       NsfHash     = 'e0269bd0dddbf46b9debb2da05013175dd537b1fbcffe0c93beeb85adf474207' }
    @{ Archive     = 'j/Just Breed (1992-12-15)(Random House)(Enix)[NES].7z'
       Nsf         = 'Just Breed (1992-12-15)(Random House)(Enix).nsf'
       ArchiveHash = '98e84102b3fc261592bcedea19b87b5ab1854bd7cfd251c3832c88a2b1bb6ad2'
       NsfHash     = 'ff06fb63276b413ee4bc23a06f05c40723505679fab307eaab57120ab2be063c' }
    @{ Archive     = 'k/King of Kings (1988-12-09)(Atlus)(Namco)[NES].7z'
       Nsf         = 'King of Kings (1988-12-09)(Atlus)(Namco).nsf'
       ArchiveHash = '44adee22e52136a297783d4a62305f12f6ba352752a13126b1c4467f4659dcef'
       NsfHash     = '68f2d74c8012c44dc4c8d1bb50abe471f9d5c5b1535d58f837f2cfd0c06ac953' }
    @{ Archive     = 'g/Gimmick! [Mr. Gimmick] (1992-01-31)(-)(Sunsoft)[NES].7z'
       Nsf         = 'Gimmick! [Mr. Gimmick] (1992-01-31)(-)(Sunsoft).nsf'
       ArchiveHash = '236ae77d32914b3952f737db3b280974e898003afa6655c86cbc797db25dea69'
       NsfHash     = 'f9b84feec6ac4cd1d8f2912accf54adb2701cd44e5eeed5e84fee7b009e16967' }
    @{ Archive     = 'g/Gimmick! EUR [Mr. Gimmick] (1992-01-31)(-)(Sunsoft)[NES].7z'
       Nsf         = 'Gimmick! EUR [Mr. Gimmick] (1992-01-31)(-)(Sunsoft).nsf'
       ArchiveHash = 'cf0a6713295dd0795b52972b63a6f37f98b605c205a825747cf04de0d88b0115'
       NsfHash     = '5b5b6ea6452a72a2e111a169593d2bcb4999743d142e781cfd819e4534fd3a1e' }
)

# ex: human-provided example file name -> SHA-256 (verified only, never fetched).
$examples = [ordered]@{
    'Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf' = '6ba6300f4a068881c76e0a5f3b2a487259f3c052ccdb99e76b67193229145177'
    'Mega Man 2 [RockMan 2 - Dr. Wily no Nazo] (1988-12-24)(Capcom).nsf' = '8ebabb08916cd49c495a5ada57dd9b99c6a8ac08556ed9a1405b58e1483e388a'
    'Teenage Mutant Ninja Turtles [Gekikame Ninja Den] (1989-05-12)(Konami).nsf' = 'f220e8d069e321f392526d41e46f5d0f72966d5a22e56d2b269607c678bd58d9'
    'Teenage Mutant Ninja Turtles II - The Arcade Game [Teenage Mutant Ninja Turtles] (1990-12-07)(Konami).nsf' = 'fc8b7d16275f2b7ac99e8269d6dd7cbcda439faf02a020f2d7813239eb43972d'
    'Teenage Mutant Ninja Turtles III - The Manhattan Project [Teenage Mutant Ninja Turtles II - The Manhattan Project] (1991-12-13)(Konami).nsf' = 'f952e28344225ffcb755b516bcedd6ad90c4499eaf30628907cedfb44553fac6'
    'Tetris (1989-11)(Nintendo R&D1)(Nintendo).nsf' = '5b4aaa53005a7d4bfc41083d46f524131b0c4602be65e8df7097c656c4502a92'
    'The Adventures Of Bayou Billy (SFX).nsf' = '27da3a18aa632860364312bbfe965e223d47e797f45c7e69efff80580ab5020b'
}

# Directly downloaded files: relative destination, URL, expected SHA-256.
$items = [System.Collections.Generic.List[object]]::new()
foreach ($path in $testRoms.Keys) {
    $items.Add([pscustomobject]@{ Path = "tr/$path"; Url = "$TestRomsBase/$path"; Hash = $testRoms[$path] })
}
$items.Add([pscustomobject]@{
        Path = 'qm/nestest.log'
        Url  = 'https://www.qmtpro.com/~nes/misc/nestest.log'
        Hash = '627c8e180b1a924dfa705c5dc6958fad7ab75a62de556173caf880ccc1337540'
    })
foreach ($name in $audioTests.Keys) {
    $items.Add([pscustomobject]@{ Path = "at/$name"; Url = "$AudioTestsBase/$name"; Hash = $audioTests[$name] })
}
$processorTests = [ordered]@{
    '10' = 'bdb8e4bd7e8ca701b9793143d36b4b05ee8c9f10f55c5cc172b33124b9eec709'
    '20' = '89802c388dffbc9f2b978a4a0526d7b358ca91083045c4c802dd70d96bd15f16'
    '28' = 'f1234782f3766408079047dbdc8dc76f91eacb3b7fc2e496a58188d234982c34'
    '40' = '6d94119e50f14fa56dae56f0a00656cc28c69e8368cfb1299d4289bf9fcbc501'
    '60' = 'c8cfe548d44922d5f242bd86b8fe9fddb2eb10ac647ca07ef30dcd785e3f8f15'
    '68' = '20d8fb735f09f2fb3981b479ce2470f95bb37d8634b1d1cabffcaedab5fc3779'
    'd0' = '89c32d1502829150ad557e38abfc75c2100d4900b0dc4491b7e3326f1a49ac31'
}
foreach ($opcode in $processorTests.Keys) {
    $items.Add([pscustomobject]@{
        Path = "processor-tests/6502-$opcode.json"
        Url  = "$ProcessorTestsBase/$opcode.json"
        Hash = $processorTests[$opcode]
    })
}
$nesProcessorTests = [ordered]@{
    '69' = '8eb25776eb073dfce637c50d3adc5055d5fee7f687d4cafbcad6ae1eab810def'
    'e9' = 'c1c437ba5dc753498f6d2522c3cefc7f718ad799036c2c3a36f56a911f015d14'
    '73' = '40bae173b589a3a8b2f92dbfb987eb07597a2b322409e60e3d5a0fbbc21e5596'
    'f3' = 'c6503504e1d602572e653dce6e58bd1c4a017072ae148cf275c64056f7861198'
    '6b' = '75cbf1929269dc3a91bbe324058b61d0ce68dba0575252bb23d961d7b91a2012'
    '93' = '17b5735e981bcd73163acaa7733b1dd6fced3673ebec4562ddeedaf05167862b'
    '9b' = 'a9892b940da12aa14c08d3c4c062fb804ca6ae568c4416c3408d00467ed05d14'
    '9c' = '7f86ddc3c8cc4dc4a78763a6fc0a73d473192f273c9be934a94f1beafb73afdd'
    '9e' = '7399fe1afcd91c5abb584096101fc5ce526198717a8855c6f983f8fdb81dbf23'
    '9f' = '1648cce9c71df7d92040dfdeb5e6a27ca2373d7051c45e728d8e350f9b9232e8'
    '8b' = '45e8018f5b679b865c1f73502b8dcba29a5904d441aa4822009e20fecc483a32'
    'ab' = '506469a77206f564708857d65c56778a4ad1bd00e73bc5f96a297adbfdeaae9d'
}
foreach ($opcode in $nesProcessorTests.Keys) {
    $items.Add([pscustomobject]@{
        Path = "processor-tests/nes6502-$opcode.json"
        Url  = "$NesProcessorTestsBase/$opcode.json"
        Hash = $nesProcessorTests[$opcode]
    })
}

function Get-Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Test-Fixture([string]$Path, [string]$Hash) {
    (Test-Path -LiteralPath $Path) -and ((Get-Sha256 $Path) -eq $Hash)
}

function Get-EscapedUrlPath([string]$Path) {
    ($Path -split '/' | ForEach-Object { [Uri]::EscapeDataString($_) }) -join '/'
}

function Save-Verified([string]$Url, [string]$Path, [string]$Hash) {
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Path) | Out-Null
    $partial = "$Path.partial"
    Invoke-WebRequest -Uri $Url -OutFile $partial -MaximumRedirection 5
    $actual = Get-Sha256 $partial
    if ($actual -ne $Hash) {
        Remove-Item -LiteralPath $partial -Force
        throw "SHA-256 mismatch for $Url`n  expected $Hash`n  actual   $actual"
    }
    Move-Item -LiteralPath $partial -Destination $Path -Force
}

if ($ListOnly) {
    foreach ($item in $items) { Write-Host "$($item.Path)  $($item.Url)" }
    foreach ($entry in $joshw) { Write-Host "jw/$($entry.Nsf)  $JoshwBase/$($entry.Archive)" }
    foreach ($name in $examples.Keys) { Write-Host "ex/$name  (human-provided)" }
    Write-Host "Count: $($items.Count + $joshw.Count) fetched, $($examples.Count) examples"
    return
}

$problems = [System.Collections.Generic.List[string]]::new()
$fetched = 0
$present = 0

foreach ($item in $items) {
    $dest = Join-Path $OutputDir $item.Path
    if (Test-Fixture $dest $item.Hash) { $present++; continue }
    if ($Check) { $problems.Add("missing or mismatched: $($item.Path)"); continue }
    Write-Host "Get $($item.Path)"
    Save-Verified $item.Url $dest $item.Hash
    $fetched++
}

foreach ($entry in $joshw) {
    $dest = Join-Path $OutputDir "jw/$($entry.Nsf)"
    if (Test-Fixture $dest $entry.NsfHash) { $present++; continue }
    if ($Check) { $problems.Add("missing or mismatched: jw/$($entry.Nsf)"); continue }

    $archive = Join-Path $OutputDir ('jw/archives/' + ($entry.Archive -replace '^.*/', ''))
    if (-not (Test-Fixture $archive $entry.ArchiveHash)) {
        Write-Host "Get jw/archives/$($entry.Archive)"
        Save-Verified "$JoshwBase/$(Get-EscapedUrlPath $entry.Archive)" $archive $entry.ArchiveHash
    }
    $extract = Join-Path $OutputDir "jw/archives/extract-$([Guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Force -Path $extract | Out-Null
    try {
        $tar = if ($env:SystemRoot) { Join-Path $env:SystemRoot 'System32\tar.exe' } else { 'tar' }
        & $tar -xf $archive -C $extract
        if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $archive" }
        $found = Get-ChildItem -LiteralPath $extract -Recurse -File |
            Where-Object { $_.Name -eq $entry.Nsf } | Select-Object -First 1
        if (-not $found) { throw "$($entry.Nsf) not found in $archive" }
        $actual = Get-Sha256 $found.FullName
        if ($actual -ne $entry.NsfHash) {
            throw "SHA-256 mismatch for extracted $($entry.Nsf)`n  expected $($entry.NsfHash)`n  actual   $actual"
        }
        Move-Item -LiteralPath $found.FullName -Destination $dest -Force
        Write-Host "Extracted jw/$($entry.Nsf)"
        $fetched++
    }
    finally {
        Remove-Item -LiteralPath $extract -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$examplesFound = 0
foreach ($name in $examples.Keys) {
    $path = Join-Path $ExamplesDir $name
    if (-not (Test-Path -LiteralPath $path)) {
        Write-Warning "Human-provided example missing: $path"
        continue
    }
    $actual = Get-Sha256 $path
    if ($actual -ne $examples[$name]) {
        $problems.Add("example hash mismatch: $name ($actual)")
        continue
    }
    $examplesFound++
}

if ($problems.Count -gt 0) {
    $problems | ForEach-Object { Write-Host "FAIL $_" }
    throw "NSF fixtures: $($problems.Count) problem(s)"
}
Write-Host "NSF fixtures: $($present + $fetched) verified ($fetched fetched), $examplesFound/$($examples.Count) examples verified"
Write-Host "Output: $OutputDir"

if ($Check) { return }

# Central local collection: verified NSFs are copied in and never removed or overwritten. A
# different file under an existing name is kept beside it as <stem>.<sha8>.nsf.
function Add-ToCollection([string]$Source, [string]$RelativePath, [string]$Hash) {
    $dest = Join-Path $CollectionDir $RelativePath
    if (Test-Path -LiteralPath $dest) {
        if ((Get-Sha256 $dest) -eq $Hash) { return 0 }
        $dest = Join-Path (Split-Path -Parent $dest) ("{0}.{1}{2}" -f [IO.Path]::GetFileNameWithoutExtension($dest), $Hash.Substring(0, 8), [IO.Path]::GetExtension($dest))
        if (Test-Path -LiteralPath $dest) { return 0 }
    }
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null
    Copy-Item -LiteralPath $Source -Destination $dest
    return 1
}

$added = 0
foreach ($item in $items | Where-Object { $_.Path -like '*.nsf' }) {
    $added += Add-ToCollection (Join-Path $OutputDir $item.Path) "fetched/$($item.Path)" $item.Hash
}
foreach ($entry in $joshw) {
    $added += Add-ToCollection (Join-Path $OutputDir "jw/$($entry.Nsf)") "fetched/jw/$($entry.Nsf)" $entry.NsfHash
}
foreach ($name in $examples.Keys) {
    $path = Join-Path $ExamplesDir $name
    if (Test-Path -LiteralPath $path) { $added += Add-ToCollection $path "examples/$name" $examples[$name] }
}
$collected = @(Get-ChildItem -LiteralPath $CollectionDir -Recurse -File -Filter '*.nsf').Count
Write-Host "NSF collection: $added added, $collected total in $CollectionDir"
