"""Compile and verify STM32H7 llspi.h DMA direction isolation and flag cleanup against mock registers."""
import os
from pathlib import Path
import shlex
import subprocess

BOARD = Path(__file__).resolve().parents[2] / "panda/board"


def test_llspi_h7_quiesce_and_flags(tmp_path):
  driver = (BOARD / "stm32h7/llspi.h").read_text()
  chip = (BOARD / "stm32h7/inc/stm32h725xx.h").read_text()
  prefixes = (
    "#define SPI_CFG1_RXDMAEN",
    "#define SPI_CFG1_TXDMAEN",
    "#define SPI_CR1_SPE",
    "#define SPI_SR_RXP",
    "#define SPI_SR_TXC",
    "#define SPI_IER_EOTIE",
    "#define DMA_SxCR_EN",
    "#define DMA_LIFCR_CTCIF2",
    "#define DMA_LIFCR_CHTIF2",
    "#define DMA_LIFCR_CTEIF2",
    "#define DMA_LIFCR_CDMEIF2",
    "#define DMA_LIFCR_CFEIF2",
    "#define DMA_LIFCR_CTCIF3",
    "#define DMA_LIFCR_CHTIF3",
    "#define DMA_LIFCR_CTEIF3",
    "#define DMA_LIFCR_CDMEIF3",
    "#define DMA_LIFCR_CFEIF3",
  )
  constants = "\n".join(line for line in chip.splitlines() if line.startswith(prefixes))
  # Exercise the DMA start/stop and IRQ paths; omit llspi_init() register/NVIC setup.
  body = driver[:driver.index("void llspi_init(void)")]
  source = tmp_path / "llspi.c"
  source.write_text(constants + r"""
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>

#define ENABLE_SPI 1
typedef struct { volatile uint32_t CR, NDTR, PAR, M0AR; } DMA_Stream_TypeDef;
typedef struct { volatile uint32_t LIFCR; } DMA_TypeDef;
typedef struct { volatile uint32_t CR1, CFG1, IER, SR, IFCR, RXDR, TXDR; } SPI_TypeDef;

DMA_Stream_TypeDef stream2, stream3;
DMA_TypeDef dma2;
SPI_TypeDef spi4;
#define DMA2_Stream2 (&stream2)
#define DMA2_Stream3 (&stream3)
#define DMA2 (&dma2)
#define SPI4 (&spi4)

unsigned critical_depth, rx_done_calls, tx_done_calls, last_ifcr_write, last_lifcr_write;
bool last_tx_reset;
#define ENTER_CRITICAL() (++critical_depth)
#define EXIT_CRITICAL() (--critical_depth)
static void register_set(volatile uint32_t *addr, uint32_t val, uint32_t mask) {
  *addr = (*addr & ~mask) | (val & mask);
}
static void register_set_bits(volatile uint32_t *addr, uint32_t val) { *addr |= val; }
static void register_clear_bits(volatile uint32_t *addr, uint32_t val) { *addr &= ~val; }
static void spi_rx_done(void) { rx_done_calls++; }
static void spi_tx_done(bool reset) { tx_done_calls++; last_tx_reset = reset; }
""" + body + r"""
#endif

int main(void) {
  uint8_t rx_buf[16] = {0};
  uint8_t tx_buf[16] = {0x1f};

  // Switch from TX (with stale TXDMAEN, EN, LIFCR, IFCR, and spi_tx_dma_done) to RX.
  spi4.CFG1 = SPI_CFG1_TXDMAEN;
  spi4.IER = (1U << SPI_IER_EOTIE_Pos);
  spi4.CR1 = SPI_CR1_SPE;
  spi4.SR = SPI_SR_TXC;
  spi4.IFCR = 0xDEADBEEFU; // Write-only mock: verify "=" overwrites instead of "|="
  dma2.LIFCR = 0x12345678U;
  stream3.CR = DMA_SxCR_EN;
  spi_tx_dma_done = true;

  llspi_mosi_dma(rx_buf, 7);
  assert(critical_depth == 0U);
  assert((spi4.CFG1 & (SPI_CFG1_RXDMAEN | SPI_CFG1_TXDMAEN)) == SPI_CFG1_RXDMAEN);
  assert(spi4.IER == 0U);
  assert((spi4.CR1 & SPI_CR1_SPE) != 0U);
  assert(spi4.IFCR == (0x1FFU << 3U));
  assert(dma2.LIFCR == (SPI_DMA_RX_IFCR_MASK | SPI_DMA_TX_IFCR_MASK));
  assert((stream2.CR & DMA_SxCR_EN) != 0U);
  assert((stream3.CR & DMA_SxCR_EN) == 0U);
  assert(stream2.NDTR == 7U);
  assert(!spi_tx_dma_done);

  // A stray SPI4 IRQ after switching to RX must not emit spi_tx_done().
  spi4.IFCR = 0xCAFEBABEU;
  SPI4_IRQ_Handler();
  assert(tx_done_calls == 0U);
  assert(spi4.IFCR == (0x1FFU << 3U));

  // Switch from RX (with stale RXDMAEN, EN, and spi_tx_dma_done) to TX.
  spi4.CFG1 = SPI_CFG1_RXDMAEN;
  spi4.IFCR = 0xAAAAAAAAU;
  dma2.LIFCR = 0U;
  stream2.CR = DMA_SxCR_EN;
  stream3.CR = 0U;
  spi_tx_dma_done = true;

  llspi_miso_dma(tx_buf, 1);
  assert(critical_depth == 0U);
  assert((spi4.CFG1 & (SPI_CFG1_RXDMAEN | SPI_CFG1_TXDMAEN)) == SPI_CFG1_TXDMAEN);
  assert(spi4.IER == (1U << SPI_IER_EOTIE_Pos));
  assert((spi4.CR1 & SPI_CR1_SPE) != 0U);
  assert(spi4.IFCR == (0x1FFU << 3U));
  assert(dma2.LIFCR == (SPI_DMA_RX_IFCR_MASK | SPI_DMA_TX_IFCR_MASK));
  assert((stream2.CR & DMA_SxCR_EN) == 0U);
  assert((stream3.CR & DMA_SxCR_EN) != 0U);
  assert(stream3.NDTR == 1U);
  assert(!spi_tx_dma_done);

  // Normal TX completion fires spi_tx_done(false) exactly once.
  DMA2_Stream3_IRQ_Handler();
  assert(spi_tx_dma_done);
  assert(dma2.LIFCR == DMA_LIFCR_CTCIF3);
  spi4.SR = SPI_SR_TXC;
  SPI4_IRQ_Handler();
  assert(tx_done_calls == 1U && !last_tx_reset && !spi_tx_dma_done);
  SPI4_IRQ_Handler();
  assert(tx_done_calls == 1U);

  // RX DMA completion invokes spi_rx_done() and clears CTCIF2.
  DMA2_Stream2_IRQ_Handler();
  assert(rx_done_calls == 1U && dma2.LIFCR == DMA_LIFCR_CTCIF2);

  // Bounded disable wait must terminate even if a mock stream stays stuck enabled.
  stream2.CR = DMA_SxCR_EN;
  llspi_wait_dma_disabled(&stream2);
  return 0;
}
""")
  exe = tmp_path / "llspi"
  subprocess.run(
    [*shlex.split(os.getenv("CC", "cc")), "-std=c11", "-Werror", "-Wno-pointer-to-int-cast", source, "-o", exe],
    check=True,
  )
  subprocess.run([exe], check=True, cwd=tmp_path, timeout=5)
